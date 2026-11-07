//! 稠密轨迹重构（Dense Track Synthesizer）
//!
//! 将客户端上报的离散打卡点（Waypoints）插值重建为符合人体动力学与真实 GPS
//! 传感器特性的 1 Hz 连续轨迹流，供后台数据管道重现运动路径、计算瞬时速度
//! 曲线与步频分布使用。
//!
//! # 算法流程
//!
//! 1. **清洗与校验**：经纬度范围 / NaN 校验、时间戳严格递增校验、坐标统一
//!    归一化到 6 位小数；连续重合点（间距 < 0.5 m）会被合并，避免样条控制点
//!    退化。时间戳单位（秒 / 毫秒）按数值量级自动识别，输出与输入同单位。
//! 2. **几何插值**：在局部切平面（东-北坐标，单位米）内构造 Centripetal
//!    Catmull-Rom 样条（α = 0.5），首尾用镜像幻影控制点补全，保证曲线严格
//!    经过每个打卡点、且切线 / 曲率连续，还原转弯时的自然弧度；随后对每段
//!    曲线做弧长参数化（预采样查找表），按等弧长比例取点，避免参数域上的
//!    速度畸变。
//! 3. **时空动力学校准**：依据相邻打卡点真实时间差 Δt 与采样周期决定每段
//!    输出点数（间隔过短时平滑压缩点数，间隔过长时按 1 Hz 稳定补齐）。时间
//!    维保持等间隔（严格 1 Hz 节奏），把 AR-1 速度扰动映射为段内的非均匀
//!    弧长采样；每段总时长严格等于 Δt，整体平均配速与打卡记录吻合。
//! 4. **传感器噪声仿真**：用 Ornstein-Uhlenbeck 过程（低通滤波的随机游走）
//!    生成 0.5~1.5 m 量级的水平漂移，叠加到几何点上；打卡点作为锚点偏移
//!    归零并在邻域平滑过渡，消除数学上绝对平滑的「人造轨迹感」。
//! 5. **运动学派生**：基于无噪几何计算瞬时速度（中心差分 + 三点平滑），再按
//!    相对速度把步频自适应映射到配置的目标区间（默认 155~175 SPM）。
//!
//! # 边界处理
//!
//! - 输入少于 2 个有效打卡点、坐标非法、时间戳非严格递增时返回 [`TrackError`]。
//! - 相邻打卡点间隔小于一个采样周期时，该段仅输出首尾两个点（不会硬凑采样点）。
//! - 相邻打卡点间隔很长时，按 1 Hz 补齐；单段 / 整条轨迹的样本数有上限保护。
//! - 坐标全部重合（无空间位移）时视为退化轨迹并返回错误。

use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::fmt;

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 地球平均半径（米），与 Haversine 公式保持一致。
const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// 相邻打卡点间距小于该阈值时视为「重合点」并合并，避免样条退化。
const COINCIDENT_DISTANCE_M: f64 = 0.5;

/// 整条轨迹允许输出的最大样本数（约 5.7 天 @ 1 Hz），防止异常输入耗尽内存。
const MAX_TOTAL_SAMPLES: usize = 500_000;

/// 单段允许输出的最大样本数。
const MAX_SEGMENT_SAMPLES: usize = 500_000;

/// 每段 Catmull-Rom 曲线的弧长预采样细分数。
const ARC_SUBDIVISIONS: usize = 64;

/// 时间戳按「毫秒」解释的阈值：大于该量级视为毫秒时间戳（约 1973 年之后的秒级时间戳远小于此值）。
const MILLISECOND_TIMESTAMP_THRESHOLD: u64 = 100_000_000_000;

// ---------------------------------------------------------------------------
// 公开数据结构
// ---------------------------------------------------------------------------

/// 客户端上报的离散打卡点。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SparseNode {
    /// 纬度（十进制度，[-90, 90]）。
    pub latitude: f64,
    /// 经度（十进制度，[-180, 180]）。
    pub longitude: f64,
    /// Unix 时间戳（秒级或毫秒级，需严格递增）。
    pub timestamp: i64,
}

/// 稠密化后的上报轨迹点（1 Hz 量级）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DensePathNode {
    /// 纬度，保留 6 位小数（约 0.11 m 精度）。
    pub lat: f64,
    /// 经度，保留 6 位小数（约 0.11 m 精度）。
    pub lng: f64,
    /// Unix 时间戳，单位与输入一致（秒 / 毫秒），严格递增。
    pub timestamp: i64,
    /// 瞬时速度（m/s），带平滑的加减速过渡。
    pub speed: f64,
    /// 瞬时步频（SPM，步/分钟），随速度自适应。
    pub cadence: f64,
}

/// 轨迹合成配置。所有字段均可选，实现 [`Default`]，并支持 serde 缺省字段。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SynthesisConfig {
    /// 采样周期（秒），默认 1.0。
    ///
    /// 当输入时间戳为秒级时，实际输出间隔的下限为 1 秒（整数时间戳无法表示更细粒度）。
    pub sample_period_sec: f64,
    /// 目标平均步频区间下限（SPM），默认 155。
    pub cadence_min_spm: f64,
    /// 目标平均步频区间上限（SPM），默认 175。
    pub cadence_max_spm: f64,
    /// GPS 水平漂移噪声振幅（米），默认 0.8，构造时被钳制到 [0, 1.5]。
    ///
    /// 0 表示关闭噪声仿真；实际漂移轨迹为振幅不超过该值的低频随机游走。
    pub gps_noise_meters: f64,
    /// 速度波动系数（AR-1 新息标准差），默认 0.06，允许范围 [0, 0.25]。
    pub speed_fluctuation: f64,
    /// 伪随机数种子，默认固定值，保证同样输入得到同样输出。
    pub random_seed: u64,
}

impl Default for SynthesisConfig {
    fn default() -> Self {
        Self {
            sample_period_sec: 1.0,
            cadence_min_spm: 155.0,
            cadence_max_spm: 175.0,
            gps_noise_meters: 0.8,
            speed_fluctuation: 0.06,
            random_seed: 0x5EED_2024_0BAD_F00D,
        }
    }
}

/// 轨迹合成过程中的错误类型。
#[derive(Debug, Clone, PartialEq)]
pub enum TrackError {
    /// 有效打卡点数量不足（至少需要 2 个）。
    InsufficientWaypoints { count: usize },
    /// 打卡点经纬度非法（NaN / 无穷 / 超出经纬度范围）。
    InvalidCoordinate {
        index: usize,
        latitude: f64,
        longitude: f64,
    },
    /// 时间戳未严格递增。
    TimestampNotStrictlyIncreasing {
        index: usize,
        previous: i64,
        current: i64,
    },
    /// 相邻时间戳跨度超出 i64 可表示范围，无法安全计算时间差。
    TimestampOutOfRange { index: usize },
    /// 所有打卡点空间位置重合，无法重构出有意义的轨迹。
    DegenerateGeometry,
    /// 配置项非法。
    InvalidConfig { field: &'static str, message: String },
    /// 预计输出样本数超过安全上限。
    TrackTooLong { samples: usize, limit: usize },
}

impl fmt::Display for TrackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientWaypoints { count } => {
                write!(f, "至少需要 2 个有效打卡点，当前仅有 {} 个", count)
            }
            Self::InvalidCoordinate {
                index,
                latitude,
                longitude,
            } => write!(
                f,
                "第 {} 个打卡点坐标非法：latitude={}, longitude={}",
                index, latitude, longitude
            ),
            Self::TimestampNotStrictlyIncreasing {
                index,
                previous,
                current,
            } => write!(
                f,
                "第 {} 个打卡点时间戳未严格递增：{} -> {}",
                index, previous, current
            ),
            Self::TimestampOutOfRange { index } => write!(
                f,
                "第 {} 个打卡点与相邻点的时间戳跨度过大，超出 i64 计算范围",
                index
            ),
            Self::DegenerateGeometry => {
                write!(f, "所有打卡点空间位置重合，无法重构出有意义的轨迹")
            }
            Self::InvalidConfig { field, message } => {
                write!(f, "配置项 `{}` 非法：{}", field, message)
            }
            Self::TrackTooLong { samples, limit } => {
                write!(
                    f,
                    "预计输出 {} 个轨迹点，超过安全上限 {}，请检查打卡点时间间隔",
                    samples, limit
                )
            }
        }
    }
}

impl std::error::Error for TrackError {}

// ---------------------------------------------------------------------------
// 公开入口
// ---------------------------------------------------------------------------

/// 将离散打卡点序列稠密化为 1 Hz 量级的连续轨迹。
///
/// * `waypoints` —— 客户端上报的离散打卡点，要求时间戳严格递增（否则返回错误）。
/// * `config` —— 可选合成配置，`None` 使用 [`SynthesisConfig::default`]。
///
/// 成功时返回按时间严格递增的轨迹点集，首尾点的坐标与时间戳与输入首尾
/// 打卡点绝对对齐；若某打卡点被判定为「重合点」而被合并，其时间戳可能
/// 不出现在结果中，但首尾点始终对齐。
///
/// # 示例
///
/// ```no_run
/// use shnu_runner_lib::services::path_synthesizer::{
///     synthesize_dense_track, SparseNode, SynthesisConfig,
/// };
///
/// let waypoints = vec![
///     SparseNode { latitude: 30.837721, longitude: 121.518181, timestamp: 1_700_000_000_000 },
///     SparseNode { latitude: 30.839012, longitude: 121.520344, timestamp: 1_700_000_095_000 },
/// ];
/// let dense = synthesize_dense_track(&waypoints, Some(SynthesisConfig::default()))?;
/// assert_eq!(dense.first().unwrap().timestamp, waypoints.first().unwrap().timestamp);
/// assert_eq!(dense.last().unwrap().timestamp, waypoints.last().unwrap().timestamp);
/// # Ok::<(), shnu_runner_lib::services::path_synthesizer::TrackError>(())
/// ```
pub fn synthesize_dense_track(
    waypoints: &[SparseNode],
    config: Option<SynthesisConfig>,
) -> Result<Vec<DensePathNode>, TrackError> {
    let settings = ValidatedConfig::from_config(&config.unwrap_or_default())?;
    let (anchors, units_per_second) = prepare_waypoints(waypoints)?;

    let projection = LocalProjection::new(anchors[0].latitude, anchors[0].longitude);
    let local_points: Vec<LocalPoint> = anchors
        .iter()
        .map(|waypoint| projection.to_local(waypoint.latitude, waypoint.longitude))
        .collect();

    // 样条控制点数量 n 时共有 n-1 段曲线。
    let segment_count = local_points.len() - 1;
    let arcs = build_arcs(&local_points);
    let counts = count_segment_samples(
        &anchors,
        settings.sample_period_sec,
        units_per_second,
    )?;

    let total_intervals: usize = counts.iter().sum();
    let samples = emit_samples(&anchors, &arcs, &counts, total_intervals, &settings);

    // 锚点（打卡点）在样本序列中的下标：用于噪声归零与坐标硬对齐。
    let anchor_indices: Vec<usize> = samples
        .iter()
        .enumerate()
        .filter_map(|(index, sample)| sample.anchor.then_some(index))
        .collect();
    debug_assert_eq!(anchor_indices.len(), segment_count + 1);

    let positions = apply_sensor_noise(
        &samples,
        &anchor_indices,
        settings.noise_amplitude_m,
        settings.random_seed ^ 0xA5A5_5A5A_1234_5678,
        units_per_second,
    );

    let (speeds, reference_speed) = derive_speeds(&samples, units_per_second);
    let cadences = derive_cadences(
        &speeds,
        reference_speed,
        &settings,
        settings.random_seed ^ 0x0BAD_F00D_CAFE_1234,
    );

    let mut result = Vec::with_capacity(samples.len());
    let mut anchor_cursor = 0usize;
    for (index, sample) in samples.iter().enumerate() {
        let (lat, lng) = if sample.anchor {
            let waypoint = anchors[anchor_cursor];
            anchor_cursor += 1;
            // 锚点直接使用归一化后的打卡点坐标，保证首尾点绝对对齐。
            (waypoint.latitude, waypoint.longitude)
        } else {
            let (latitude, longitude) = projection.to_geo(positions[index]);
            (round_coord(latitude), round_coord(longitude))
        };

        result.push(DensePathNode {
            lat,
            lng,
            timestamp: sample.timestamp,
            speed: round_to(speeds[index], 2),
            // 四舍五入后再钳制一次，保证带小数的配置区间下输出步频也绝不越界。
            cadence: round_to(cadences[index], 1)
                .clamp(settings.cadence_min_spm, settings.cadence_max_spm),
        });
    }

    debug_assert!(result.windows(2).all(|pair| pair[0].timestamp < pair[1].timestamp));
    Ok(result)
}

// ---------------------------------------------------------------------------
// 配置校验
// ---------------------------------------------------------------------------

/// 校验并归一化后的配置（内部使用）。
#[derive(Debug, Clone, Copy)]
struct ValidatedConfig {
    sample_period_sec: f64,
    cadence_min_spm: f64,
    cadence_max_spm: f64,
    noise_amplitude_m: f64,
    speed_fluctuation: f64,
    random_seed: u64,
}

impl ValidatedConfig {
    fn from_config(config: &SynthesisConfig) -> Result<Self, TrackError> {
        if !config.sample_period_sec.is_finite()
            || config.sample_period_sec <= 0.0
            || config.sample_period_sec > 3600.0
        {
            return Err(TrackError::InvalidConfig {
                field: "sample_period_sec",
                message: "采样周期必须为 (0, 3600] 秒内的有限数值".to_string(),
            });
        }
        if !config.cadence_min_spm.is_finite()
            || !config.cadence_max_spm.is_finite()
            || config.cadence_min_spm <= 0.0
            || config.cadence_max_spm <= config.cadence_min_spm
            || config.cadence_max_spm > 300.0
        {
            return Err(TrackError::InvalidConfig {
                field: "cadence_min_spm/cadence_max_spm",
                message: "步频区间必须满足 0 < 下限 < 上限 <= 300".to_string(),
            });
        }
        if !config.gps_noise_meters.is_finite() || config.gps_noise_meters < 0.0 {
            return Err(TrackError::InvalidConfig {
                field: "gps_noise_meters",
                message: "GPS 漂移噪声强度必须为非负有限数值".to_string(),
            });
        }
        if !config.speed_fluctuation.is_finite()
            || config.speed_fluctuation < 0.0
            || config.speed_fluctuation > 0.25
        {
            return Err(TrackError::InvalidConfig {
                field: "speed_fluctuation",
                message: "速度波动系数必须位于 [0, 0.25]".to_string(),
            });
        }
        Ok(Self {
            sample_period_sec: config.sample_period_sec,
            cadence_min_spm: config.cadence_min_spm,
            cadence_max_spm: config.cadence_max_spm,
            // 需求约定漂移振幅处于 0.5~1.5 m 量级，这里将上限钳制在 1.5 m。
            noise_amplitude_m: config.gps_noise_meters.clamp(0.0, 1.5),
            speed_fluctuation: config.speed_fluctuation,
            random_seed: config.random_seed,
        })
    }
}

// ---------------------------------------------------------------------------
// 输入清洗
// ---------------------------------------------------------------------------

/// 归一化后的打卡点（坐标已四舍五入到 6 位小数）。
#[derive(Debug, Clone, Copy)]
struct Waypoint {
    latitude: f64,
    longitude: f64,
    timestamp: i64,
}

/// 校验打卡点、合并重合点并识别时间戳单位。
///
/// 返回归一化后的打卡点（至少 2 个）与「每秒包含的时间戳单位数」（秒级为 1，
/// 毫秒级为 1000）。
fn prepare_waypoints(waypoints: &[SparseNode]) -> Result<(Vec<Waypoint>, f64), TrackError> {
    if waypoints.len() < 2 {
        return Err(TrackError::InsufficientWaypoints {
            count: waypoints.len(),
        });
    }

    let mut checked: Vec<Waypoint> = Vec::with_capacity(waypoints.len());
    let mut max_magnitude: u64 = 0;
    for (index, node) in waypoints.iter().enumerate() {
        if !node.latitude.is_finite()
            || !node.longitude.is_finite()
            || node.latitude.abs() > 90.0
            || node.longitude.abs() > 180.0
        {
            return Err(TrackError::InvalidCoordinate {
                index,
                latitude: node.latitude,
                longitude: node.longitude,
            });
        }
        if let Some(previous) = checked.last() {
            if node.timestamp <= previous.timestamp {
                return Err(TrackError::TimestampNotStrictlyIncreasing {
                    index,
                    previous: previous.timestamp,
                    current: node.timestamp,
                });
            }
            // 防止 i64::MIN -> i64::MAX 这类损坏输入在后续做时间差时溢出 panic。
            if node.timestamp.checked_sub(previous.timestamp).is_none() {
                return Err(TrackError::TimestampOutOfRange { index });
            }
        }
        max_magnitude = max_magnitude.max(node.timestamp.unsigned_abs());
        checked.push(Waypoint {
            latitude: round_coord(node.latitude),
            longitude: round_coord(node.longitude),
            timestamp: node.timestamp,
        });
    }

    // 秒级时间戳（约 1.7e9）远小于 1e11，毫秒级（约 1.7e12）则大于该阈值。
    let units_per_second = if max_magnitude >= MILLISECOND_TIMESTAMP_THRESHOLD {
        1000.0
    } else {
        1.0
    };

    // 合并连续重合点：首尾点必须保留（保证首尾时间戳绝对对齐），仅压缩中间点。
    let last_index = checked.len() - 1;
    let mut anchors: Vec<Waypoint> = Vec::with_capacity(checked.len());
    for (index, node) in checked.iter().enumerate() {
        let keep = index == 0 || index == last_index || {
            let previous = anchors.last().expect("首点已入列");
            haversine_m(
                previous.latitude,
                previous.longitude,
                node.latitude,
                node.longitude,
            ) >= COINCIDENT_DISTANCE_M
        };
        if keep {
            anchors.push(*node);
        }
    }

    if anchors.len() < 2 {
        return Err(TrackError::DegenerateGeometry);
    }

    // 合并后仍需保证轨迹存在真实空间位移。
    let mut spatial_length = 0.0;
    for pair in anchors.windows(2) {
        spatial_length += haversine_m(
            pair[0].latitude,
            pair[0].longitude,
            pair[1].latitude,
            pair[1].longitude,
        );
    }
    if spatial_length < COINCIDENT_DISTANCE_M {
        return Err(TrackError::DegenerateGeometry);
    }

    Ok((anchors, units_per_second))
}

/// 每段曲线的输出区间数（样本数 = 区间数 + 1）。
///
/// 区间数 = round(Δt / 采样周期)，并限制在 `[1, min(Δt, 单段上限)]`：
/// - Δt 很短（快速连续签到）时区间数为 1，该段只输出首尾两点；
/// - Δt 很长时按采样周期稳定补齐；
/// - 保证区间数不超过 Δt 的整数单位数，使整数时间戳可以严格递增。
fn count_segment_samples(
    anchors: &[Waypoint],
    sample_period_sec: f64,
    units_per_second: f64,
) -> Result<Vec<usize>, TrackError> {
    // 时间戳为整数，秒级时最小可分辨 1 秒，因此周期单位的实际下限为 1。
    let period_units = (sample_period_sec * units_per_second).max(1.0);
    let mut counts = Vec::with_capacity(anchors.len() - 1);
    let mut total = 0usize;
    for pair in anchors.windows(2) {
        let delta_units = pair[1].timestamp - pair[0].timestamp;
        let raw = (delta_units as f64 / period_units).round();
        let count = (raw as usize)
            .clamp(1, MAX_SEGMENT_SAMPLES)
            .min(delta_units as usize)
            .max(1);
        total = total.saturating_add(count);
        counts.push(count);
    }
    let estimated = total.saturating_add(1);
    if estimated > MAX_TOTAL_SAMPLES {
        return Err(TrackError::TrackTooLong {
            samples: estimated,
            limit: MAX_TOTAL_SAMPLES,
        });
    }
    Ok(counts)
}

// ---------------------------------------------------------------------------
// 几何插值（局部切平面 + Centripetal Catmull-Rom + 弧长参数化）
// ---------------------------------------------------------------------------

/// 局部切平面坐标（东向 x，北向 y，单位米）。
#[derive(Debug, Clone, Copy, Default)]
struct LocalPoint {
    x: f64,
    y: f64,
}

impl LocalPoint {
    fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }

    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    fn scaled(self, factor: f64) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }

    fn dist(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    fn lerp(self, other: Self, t: f64) -> Self {
        Self::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
        )
    }
}

/// 以首点经纬度为原点的等距圆柱局部投影（校园尺度误差可忽略）。
struct LocalProjection {
    latitude0: f64,
    longitude0: f64,
    cos_lat0: f64,
}

impl LocalProjection {
    fn new(latitude0: f64, longitude0: f64) -> Self {
        Self {
            latitude0,
            longitude0,
            cos_lat0: latitude0.to_radians().cos().max(1e-9),
        }
    }

    fn to_local(&self, latitude: f64, longitude: f64) -> LocalPoint {
        let x = EARTH_RADIUS_M * wrap_longitude(longitude - self.longitude0).to_radians()
            * self.cos_lat0;
        let y = EARTH_RADIUS_M * (latitude - self.latitude0).to_radians();
        LocalPoint::new(x, y)
    }

    fn to_geo(&self, point: LocalPoint) -> (f64, f64) {
        let latitude = self.latitude0 + (point.y / EARTH_RADIUS_M).to_degrees();
        let mut longitude = self.longitude0
            + (point.x / (EARTH_RADIUS_M * self.cos_lat0)).to_degrees();
        if longitude > 180.0 {
            longitude -= 360.0;
        } else if longitude < -180.0 {
            longitude += 360.0;
        }
        (latitude, longitude)
    }
}

/// 两点的球面大圆距离（米）。
fn haversine_m(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    let phi1 = lat1.to_radians();
    let phi2 = lat2.to_radians();
    let delta_phi = (lat2 - lat1).to_radians();
    let delta_lambda = wrap_longitude(lng2 - lng1).to_radians();
    let a = (delta_phi * 0.5).sin().powi(2)
        + phi1.cos() * phi2.cos() * (delta_lambda * 0.5).sin().powi(2);
    2.0 * EARTH_RADIUS_M * a.sqrt().min(1.0).asin()
}

/// 将经度差归一化到 [-180, 180]，兼容跨 180° 经线场景。
fn wrap_longitude(delta_degrees: f64) -> f64 {
    let mut delta = delta_degrees % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta < -180.0 {
        delta += 360.0;
    }
    delta
}

/// Barry-Goldman 样条求值使用的线性混合：`a * weight_a + b * weight_b`。
fn blend(a: LocalPoint, b: LocalPoint, weight_a: f64, weight_b: f64) -> LocalPoint {
    LocalPoint::new(
        a.x * weight_a + b.x * weight_b,
        a.y * weight_a + b.y * weight_b,
    )
}

/// Centripetal Catmull-Rom 样条（α = 0.5）在参数 `u ∈ [0, 1]` 处的取值。
///
/// 参数 `u` 映射到四控制点曲线中「中间一段」的弦长参数域，保证曲线经过
/// `start`（u = 0）与 `end`（u = 1），且不会像均匀参数化那样产生尖点 / 自交。
fn catmull_rom_centripetal(
    previous: LocalPoint,
    start: LocalPoint,
    end: LocalPoint,
    following: LocalPoint,
    u: f64,
) -> LocalPoint {
    let knot_previous = previous.dist(start).sqrt().max(1e-4);
    let knot_segment = start.dist(end).sqrt().max(1e-4);
    let knot_following = end.dist(following).sqrt().max(1e-4);

    let t0 = 0.0;
    let t1 = knot_previous;
    let t2 = t1 + knot_segment;
    let t3 = t2 + knot_following;
    let t = t1 + (t2 - t1) * u.clamp(0.0, 1.0);

    // Barry-Goldman 递归求值。
    let a1 = blend(previous, start, (t1 - t) / (t1 - t0), (t - t0) / (t1 - t0));
    let a2 = blend(start, end, (t2 - t) / (t2 - t1), (t - t1) / (t2 - t1));
    let a3 = blend(end, following, (t3 - t) / (t3 - t2), (t - t2) / (t3 - t2));
    let b1 = blend(a1, a2, (t2 - t) / (t2 - t0), (t - t0) / (t2 - t0));
    let b2 = blend(a2, a3, (t3 - t) / (t3 - t1), (t - t1) / (t3 - t1));
    blend(b1, b2, (t2 - t) / (t2 - t1), (t - t1) / (t2 - t1))
}

/// 单段曲线的弧长查找表，用于等弧长比例采样。
struct ArcTable {
    points: Vec<LocalPoint>,
    cumulative: Vec<f64>,
    length: f64,
}

impl ArcTable {
    fn new(
        previous: LocalPoint,
        start: LocalPoint,
        end: LocalPoint,
        following: LocalPoint,
    ) -> Self {
        let mut points = Vec::with_capacity(ARC_SUBDIVISIONS + 1);
        for step in 0..=ARC_SUBDIVISIONS {
            let u = step as f64 / ARC_SUBDIVISIONS as f64;
            points.push(catmull_rom_centripetal(previous, start, end, following, u));
        }

        let mut cumulative = Vec::with_capacity(points.len());
        cumulative.push(0.0);
        let mut length = 0.0;
        for index in 1..points.len() {
            length += points[index - 1].dist(points[index]);
            cumulative.push(length);
        }
        Self {
            points,
            cumulative,
            length,
        }
    }

    /// 返回弧长比例为 `fraction ∈ [0, 1]` 处的曲线点。
    fn point_at(&self, fraction: f64) -> LocalPoint {
        if self.length <= 1e-9 {
            return self.points[0];
        }
        let target = fraction.clamp(0.0, 1.0) * self.length;
        let upper = self.cumulative.partition_point(|&value| value < target);
        if upper == 0 {
            return self.points[0];
        }
        if upper >= self.cumulative.len() {
            return *self.points.last().expect("查找表非空");
        }
        let lower = upper - 1;
        let span = self.cumulative[upper] - self.cumulative[lower];
        let local = if span > 1e-12 {
            (target - self.cumulative[lower]) / span
        } else {
            0.0
        };
        self.points[lower].lerp(self.points[upper], local)
    }
}

/// 为每段曲线构造弧长查找表；首尾用镜像幻影点补全 Catmull-Rom 控制点。
fn build_arcs(points: &[LocalPoint]) -> Vec<ArcTable> {
    let segment_count = points.len() - 1;
    let mut arcs = Vec::with_capacity(segment_count);
    for index in 0..segment_count {
        let previous = if index == 0 {
            points[0].scaled(2.0).sub(points[1])
        } else {
            points[index - 1]
        };
        let start = points[index];
        let end = points[index + 1];
        let following = if index + 2 < points.len() {
            points[index + 2]
        } else {
            points[points.len() - 1]
                .scaled(2.0)
                .sub(points[points.len() - 2])
        };
        arcs.push(ArcTable::new(previous, start, end, following));
    }
    arcs
}

// ---------------------------------------------------------------------------
// 时空校准与采样
// ---------------------------------------------------------------------------

/// 一个待输出样本：无噪几何位置 + 时间戳 + 是否为打卡点锚点。
#[derive(Debug, Clone, Copy)]
struct TimedSample {
    ideal: LocalPoint,
    timestamp: i64,
    anchor: bool,
}

/// 伪随机数发生器（SplitMix64），避免为算法模块引入额外依赖。
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    /// 均匀分布 [0, 1)。
    fn next_unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// 标准正态分布（Box-Muller 变换）。
    fn next_gaussian(&mut self) -> f64 {
        let u1 = self.next_unit().max(1e-12);
        let u2 = self.next_unit();
        (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
    }
}

/// 按 1 Hz 目标生成样本序列，并完成 AR-1 速度扰动下的空间采样分配。
///
/// 时间维按段内等间隔推进（严格 1 Hz 节奏），位置维按速度因子累积取点：
/// 速度快的时段覆盖更长弧长，归一化后每段总弧长 / 总时长严格等于打卡记录，
/// 同时段内存在平滑的速度波动。该实现不依赖时间戳的整数分辨率，因此毫秒
/// 级与秒级输入都能保留速度微波动。
fn emit_samples(
    anchors: &[Waypoint],
    arcs: &[ArcTable],
    counts: &[usize],
    total_intervals: usize,
    settings: &ValidatedConfig,
) -> Vec<TimedSample> {
    /// AR-1 状态保持系数。
    const AR_PHI: f64 = 0.82;
    /// 单样本速度因子的最大偏离（±18%）。
    const AR_LIMIT: f64 = 0.18;
    /// 起跑 / 终点阶段的轻微加减速过渡区间长度。
    const RAMP_INTERVALS: usize = 3;

    let mut samples = Vec::with_capacity(total_intervals + 1);
    let mut rng = Rng::new(settings.random_seed);
    let mut ar_state = 0.0_f64;
    let mut global_interval = 0usize;

    for (segment_index, &interval_count) in counts.iter().enumerate() {
        let delta_units = anchors[segment_index + 1].timestamp - anchors[segment_index].timestamp;

        // 1) 生成该段每个时间片的相对速度因子（AR-1 + 起止过渡）。
        let mut factors = Vec::with_capacity(interval_count);
        for _ in 0..interval_count {
            ar_state = AR_PHI * ar_state + settings.speed_fluctuation * rng.next_gaussian();
            let mut factor = 1.0 + ar_state.clamp(-AR_LIMIT, AR_LIMIT);
            if total_intervals >= RAMP_INTERVALS * 4 {
                if global_interval < RAMP_INTERVALS {
                    // 起步：0.86 → 1.0
                    factor *= 0.86 + 0.14 * ((global_interval + 1) as f64 / RAMP_INTERVALS as f64);
                } else if global_interval + RAMP_INTERVALS >= total_intervals {
                    // 冲刺结束：1.0 → 0.86
                    factor *= 0.86
                        + 0.14 * ((total_intervals - global_interval) as f64
                            / RAMP_INTERVALS as f64);
                }
            }
            factors.push(factor.clamp(0.75, 1.25));
            global_interval += 1;
        }

        // 2) 位置比例按相对速度因子累积：速度快的时段在同一 Δt 内覆盖更长弧长。
        //    时间片保持等间隔（1 Hz 稳定），速度波动体现在空间采样上；这样
        //    秒级（整数时间戳）与毫秒级输入都能保留 AR-1 微波动。
        let factor_sum: f64 = factors.iter().sum();
        let mut position_fractions = Vec::with_capacity(interval_count + 1);
        position_fractions.push(0.0);
        let mut running = 0.0;
        for factor in &factors {
            running += factor / factor_sum;
            position_fractions.push(running);
        }
        if let Some(last) = position_fractions.last_mut() {
            *last = 1.0;
        }

        // 3) 生成样本：时间等间隔（严格 1 Hz 节奏），位置按速度因子非均匀采样。
        //    除首段外跳过 k = 0，避免与上一段终点时间戳重复。
        let first_k = if segment_index == 0 { 0 } else { 1 };
        for (k, position_fraction) in position_fractions
            .iter()
            .enumerate()
            .take(interval_count + 1)
            .skip(first_k)
        {
            let ideal = arcs[segment_index].point_at(*position_fraction);
            let time_fraction = k as f64 / interval_count as f64;
            let raw_timestamp =
                anchors[segment_index].timestamp as f64 + delta_units as f64 * time_fraction;
            // 整数时间戳的严格递增保护：第 k 个样本至少留出 k 个单位，且为后续样本预留空间。
            let lower_bound = anchors[segment_index].timestamp + k as i64;
            let upper_bound = anchors[segment_index + 1].timestamp - (interval_count - k) as i64;
            let timestamp = (raw_timestamp.round() as i64).clamp(lower_bound, upper_bound);

            samples.push(TimedSample {
                ideal,
                timestamp,
                anchor: k == 0 || k == interval_count,
            });
        }
    }

    samples
}

/// 叠加低频 GPS 漂移噪声。
///
/// 使用离散 Ornstein-Uhlenbeck 过程（低通滤波随机游走）逐轴生成漂移量，
/// 漂移向量模长被钳制在 `amplitude_m` 以内；打卡点锚点处窗口权重为 0，
/// 锚点附近 3 个样本内平滑过渡，既保留锚点坐标精度又消除绝对平滑感。
fn apply_sensor_noise(
    samples: &[TimedSample],
    anchor_indices: &[usize],
    amplitude_m: f64,
    seed: u64,
    units_per_second: f64,
) -> Vec<LocalPoint> {
    if amplitude_m <= 0.0 {
        return samples.iter().map(|sample| sample.ideal).collect();
    }

    /// 漂移过程的相关时间（秒），数值越大漂移越「低频」。
    const DRIFT_CORRELATION_SEC: f64 = 7.0;
    /// 每轴稳态标准差相对振幅的比例。
    const DRIFT_STD_RATIO: f64 = 0.45;
    /// 锚点邻域噪声过渡样本数。
    const ANCHOR_TRANSITION_SAMPLES: f64 = 3.0;

    let mut rng = Rng::new(seed);
    let mut drift_x = 0.0_f64;
    let mut drift_y = 0.0_f64;
    let stationary_std = amplitude_m * DRIFT_STD_RATIO;
    let mut anchor_cursor = 0usize;
    let mut previous_timestamp = samples.first().map_or(0, |sample| sample.timestamp);
    let mut positions = Vec::with_capacity(samples.len());

    for (index, sample) in samples.iter().enumerate() {
        let delta_sec = if index == 0 {
            0.0
        } else {
            ((sample.timestamp - previous_timestamp) as f64 / units_per_second).max(1e-3)
        };
        previous_timestamp = sample.timestamp;

        if index > 0 {
            let phi = (-delta_sec / DRIFT_CORRELATION_SEC).exp();
            let innovation = stationary_std * (1.0 - phi * phi).sqrt();
            drift_x = phi * drift_x + innovation * rng.next_gaussian();
            drift_y = phi * drift_y + innovation * rng.next_gaussian();
            let magnitude = drift_x.hypot(drift_y);
            if magnitude > amplitude_m {
                let scale = amplitude_m / magnitude;
                drift_x *= scale;
                drift_y *= scale;
            }
        }

        // 定位当前样本最近的锚点，计算锚点衰减窗口（锚点处为 0）。
        while anchor_cursor + 1 < anchor_indices.len() && anchor_indices[anchor_cursor + 1] <= index {
            anchor_cursor += 1;
        }
        let mut nearest_distance = usize::MAX;
        if anchor_indices[anchor_cursor] <= index {
            nearest_distance = index - anchor_indices[anchor_cursor];
        }
        if anchor_cursor + 1 < anchor_indices.len() {
            nearest_distance =
                nearest_distance.min(anchor_indices[anchor_cursor + 1] - index);
        }
        let window = smoothstep((nearest_distance as f64 / ANCHOR_TRANSITION_SAMPLES).min(1.0));

        positions.push(sample.ideal.add(LocalPoint::new(
            drift_x * window,
            drift_y * window,
        )));
    }

    positions
}

/// 平滑阶跃函数，输入输出均位于 [0, 1]。
fn smoothstep(value: f64) -> f64 {
    let value = value.clamp(0.0, 1.0);
    value * value * (3.0 - 2.0 * value)
}

// ---------------------------------------------------------------------------
// 运动学派生（速度 / 步频）
// ---------------------------------------------------------------------------

/// 由无噪几何与时间戳计算瞬时速度（m/s），并返回全程平均速度。
///
/// 先以中心差分求速度，再做三点加权平滑，使加减速过渡自然；速度基于
/// 无噪几何，避免 GPS 抖动污染速度曲线。
fn derive_speeds(samples: &[TimedSample], units_per_second: f64) -> (Vec<f64>, f64) {
    let count = samples.len();
    let mut lengths = Vec::with_capacity(count.saturating_sub(1));
    let mut durations = Vec::with_capacity(count.saturating_sub(1));
    for pair in samples.windows(2) {
        lengths.push(pair[1].ideal.dist(pair[0].ideal));
        durations.push(
            ((pair[1].timestamp - pair[0].timestamp) as f64 / units_per_second).max(1e-6),
        );
    }

    let mut speeds = vec![0.0_f64; count];
    if count >= 2 {
        for index in 0..count {
            speeds[index] = if index == 0 {
                lengths[0] / durations[0]
            } else if index == count - 1 {
                lengths[count - 2] / durations[count - 2]
            } else {
                (lengths[index - 1] + lengths[index]) / (durations[index - 1] + durations[index])
            };
        }
        if count >= 3 {
            let raw = speeds.clone();
            for index in 1..count - 1 {
                speeds[index] =
                    0.25 * raw[index - 1] + 0.5 * raw[index] + 0.25 * raw[index + 1];
            }
        }
    }
    // 夹到人体合理范围，避免样条极端曲率导致的离群速度。
    for speed in &mut speeds {
        *speed = speed.clamp(0.0, 12.0);
    }

    let total_length: f64 = lengths.iter().sum();
    let total_duration: f64 = durations.iter().sum();
    let reference_speed = if total_duration > 0.0 {
        total_length / total_duration
    } else {
        0.0
    };
    (speeds, reference_speed)
}

/// 根据瞬时速度自适应映射步频。
///
/// 以全程平均速度为参考：低于平均速度时向区间下限靠拢，高于平均速度时向
/// 区间上限靠拢，平均步频落在目标区间中部；叠加轻微 AR-1 抖动并钳制在配置
/// 区间内。
fn derive_cadences(
    speeds: &[f64],
    reference_speed: f64,
    settings: &ValidatedConfig,
    seed: u64,
) -> Vec<f64> {
    let low = settings.cadence_min_spm;
    let high = settings.cadence_max_spm;
    let middle = 0.5 * (low + high);
    let mut rng = Rng::new(seed);

    speeds
        .iter()
        .map(|&speed| {
            let base = if reference_speed <= 0.5 {
                // 几乎静止时退化到区间下限，避免除零。
                low
            } else {
                let ratio = speed / reference_speed;
                if ratio >= 1.0 {
                    middle + (high - middle) * (ratio - 1.0).min(1.0)
                } else {
                    low + (middle - low) * ratio.clamp(0.0, 1.0)
                }
            };
            let jitter = 0.35 * rng.next_gaussian().clamp(-1.5, 1.5);
            (base + jitter).clamp(low, high)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 数值辅助
// ---------------------------------------------------------------------------

/// 四舍五入到指定小数位。
fn round_to(value: f64, decimals: i32) -> f64 {
    let factor = 10.0_f64.powi(decimals);
    (value * factor).round() / factor
}

/// 坐标保留 6 位小数。
fn round_coord(value: f64) -> f64 {
    round_to(value, 6)
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 上海师范大学奉贤校区附近的 4 个典型打卡点（3 段行程，约 663 m / 330 s）。
    fn typical_waypoints() -> Vec<SparseNode> {
        let base = 1_700_000_000_000_i64;
        vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: base,
            },
            SparseNode {
                latitude: 30.839012,
                longitude: 121.520344,
                timestamp: base + 95_000,
            },
            SparseNode {
                latitude: 30.840563,
                longitude: 121.519607,
                timestamp: base + 200_000,
            },
            SparseNode {
                latitude: 30.839845,
                longitude: 121.517392,
                timestamp: base + 330_000,
            },
        ]
    }

    fn output_at_timestamp(track: &[DensePathNode], timestamp: i64) -> Option<&DensePathNode> {
        track.iter().find(|node| node.timestamp == timestamp)
    }

    #[test]
    fn synthesizes_dense_track_for_typical_waypoints() {
        let waypoints = typical_waypoints();
        let track = synthesize_dense_track(&waypoints, None).expect("典型轨迹应能成功合成");

        // 1. 时间戳严格递增，且首尾与打卡记录绝对对齐。
        assert!(
            track.windows(2).all(|pair| pair[0].timestamp < pair[1].timestamp),
            "输出时间戳必须严格递增"
        );
        assert_eq!(track.first().unwrap().timestamp, waypoints[0].timestamp);
        assert_eq!(
            track.last().unwrap().timestamp,
            waypoints.last().unwrap().timestamp
        );

        // 2. 点位密度：总时长 330 s，1 Hz 采样应输出 331 个点。
        let total_span_sec = (waypoints.last().unwrap().timestamp
            - waypoints.first().unwrap().timestamp)
            / 1000;
        assert_eq!(track.len() as i64, total_span_sec + 1);
        // 段内相邻间隔应在 1 Hz 附近（含 AR-1 速度波动导致的小幅伸缩）。
        for pair in track.windows(2) {
            let delta = pair[1].timestamp - pair[0].timestamp;
            assert!(
                (700..=1400).contains(&delta),
                "1 Hz 轨迹的相邻时间间隔异常：{} ms",
                delta
            );
        }

        // 3. 首尾坐标与打卡点一致（6 位小数）。
        let first = track.first().unwrap();
        let last = track.last().unwrap();
        assert!((first.lat - waypoints[0].latitude).abs() < 1e-6);
        assert!((first.lng - waypoints[0].longitude).abs() < 1e-6);
        assert!((last.lat - waypoints.last().unwrap().latitude).abs() < 1e-6);
        assert!((last.lng - waypoints.last().unwrap().longitude).abs() < 1e-6);

        // 4. 每个内部打卡点都以原坐标、原时间戳出现在结果中（样条经过锚点）。
        for waypoint in &waypoints {
            let node = output_at_timestamp(&track, waypoint.timestamp).unwrap_or_else(|| {
                panic!("打卡点时间戳 {} 未出现在稠密轨迹中", waypoint.timestamp)
            });
            assert!((node.lat - waypoint.latitude).abs() < 1e-6);
            assert!((node.lng - waypoint.longitude).abs() < 1e-6);
        }

        // 5. 经纬度保留 6 位小数。
        for node in &track {
            assert!((node.lat * 1e6 - (node.lat * 1e6).round()).abs() < 1e-6);
            assert!((node.lng * 1e6 - (node.lng * 1e6).round()).abs() < 1e-6);
        }

        // 6. 速度合理且与整体平均配速吻合；步频落在默认目标区间。
        for node in &track {
            assert!(node.speed.is_finite() && (0.0..=12.0).contains(&node.speed));
            assert!(node.cadence.is_finite() && (155.0..=175.0).contains(&node.cadence));
        }
        let mut straight_length = 0.0;
        for pair in waypoints.windows(2) {
            straight_length += haversine_m(
                pair[0].latitude,
                pair[0].longitude,
                pair[1].latitude,
                pair[1].longitude,
            );
        }
        let expected_average_speed = straight_length / total_span_sec as f64;
        let mean_speed: f64 =
            track.iter().map(|node| node.speed).sum::<f64>() / track.len() as f64;
        assert!(
            (mean_speed - expected_average_speed).abs() / expected_average_speed < 0.25,
            "平均速度 {} 与打卡记录平均配速 {} 偏差过大",
            mean_speed,
            expected_average_speed
        );

        let mean_cadence: f64 =
            track.iter().map(|node| node.cadence).sum::<f64>() / track.len() as f64;
        assert!(
            (155.0..=175.0).contains(&mean_cadence),
            "平均步频 {} 未落入目标区间",
            mean_cadence
        );

        // 7. 结果确定性：相同输入与配置输出完全一致。
        let again = synthesize_dense_track(&waypoints, None).unwrap();
        assert_eq!(track, again);
    }

    #[test]
    fn short_interval_is_compressed() {
        // 快速连续签到：相邻间隔仅 1 秒。
        let waypoints = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 1_700_000_000,
            },
            SparseNode {
                latitude: 30.837800,
                longitude: 121.518300,
                timestamp: 1_700_000_001,
            },
            SparseNode {
                latitude: 30.837900,
                longitude: 121.518420,
                timestamp: 1_700_000_002,
            },
        ];
        let track = synthesize_dense_track(&waypoints, None).unwrap();
        // 每段仅输出首尾两点，不做无意义的 1 Hz 硬补齐。
        assert_eq!(track.len(), 3);
        assert_eq!(track[0].timestamp, 1_700_000_000);
        assert_eq!(track[1].timestamp, 1_700_000_001);
        assert_eq!(track[2].timestamp, 1_700_000_002);
    }

    #[test]
    fn long_gap_is_filled_at_one_hz() {
        // 10 分钟长间隔：按 1 Hz 稳定补齐。
        let waypoints = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 1_700_000_000,
            },
            SparseNode {
                latitude: 30.844000,
                longitude: 121.525000,
                timestamp: 1_700_000_600,
            },
        ];
        let track = synthesize_dense_track(&waypoints, None).unwrap();
        assert_eq!(track.len(), 601);
        assert_eq!(track.first().unwrap().timestamp, 1_700_000_000);
        assert_eq!(track.last().unwrap().timestamp, 1_700_000_600);
    }

    #[test]
    fn second_unit_timestamps_are_supported() {
        let waypoints = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 1_700_000_000,
            },
            SparseNode {
                latitude: 30.838500,
                longitude: 121.519200,
                timestamp: 1_700_000_060,
            },
            SparseNode {
                latitude: 30.839300,
                longitude: 121.520000,
                timestamp: 1_700_000_150,
            },
        ];
        let track = synthesize_dense_track(&waypoints, None).unwrap();
        // 秒级时间戳按秒补齐，总时长 150 s -> 151 个点。
        assert_eq!(track.len(), 151);
        assert_eq!(track.last().unwrap().timestamp, 1_700_000_150);
        assert!(track
            .windows(2)
            .all(|pair| pair[0].timestamp < pair[1].timestamp));
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        // 空输入 / 单点输入。
        assert!(matches!(
            synthesize_dense_track(&[], None),
            Err(TrackError::InsufficientWaypoints { count: 0 })
        ));
        assert!(matches!(
            synthesize_dense_track(
                &[SparseNode {
                    latitude: 30.0,
                    longitude: 121.0,
                    timestamp: 1_700_000_000,
                }],
                None,
            ),
            Err(TrackError::InsufficientWaypoints { count: 1 })
        ));

        // 时间戳未严格递增。
        let non_increasing = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 1_700_000_010,
            },
            SparseNode {
                latitude: 30.838000,
                longitude: 121.518400,
                timestamp: 1_700_000_010,
            },
        ];
        assert!(matches!(
            synthesize_dense_track(&non_increasing, None),
            Err(TrackError::TimestampNotStrictlyIncreasing { index: 1, .. })
        ));

        // 坐标非法（NaN）。
        let invalid_coordinate = vec![
            SparseNode {
                latitude: f64::NAN,
                longitude: 121.518181,
                timestamp: 1_700_000_000,
            },
            SparseNode {
                latitude: 30.838000,
                longitude: 121.518400,
                timestamp: 1_700_000_010,
            },
        ];
        assert!(matches!(
            synthesize_dense_track(&invalid_coordinate, None),
            Err(TrackError::InvalidCoordinate { index: 0, .. })
        ));

        // 时间戳跨度溢出 i64（极端损坏输入）应返回错误而不是 panic。
        let overflow_timestamps = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: i64::MIN,
            },
            SparseNode {
                latitude: 30.838000,
                longitude: 121.518400,
                timestamp: i64::MAX,
            },
        ];
        assert!(matches!(
            synthesize_dense_track(&overflow_timestamps, None),
            Err(TrackError::TimestampOutOfRange { index: 1 })
        ));

        // 配置非法：步频区间颠倒。
        let bad_config = SynthesisConfig {
            cadence_min_spm: 180.0,
            cadence_max_spm: 160.0,
            ..SynthesisConfig::default()
        };
        assert!(matches!(
            synthesize_dense_track(&typical_waypoints(), Some(bad_config)),
            Err(TrackError::InvalidConfig { .. })
        ));

        // 所有打卡点坐标重合 -> 退化轨迹。
        let coincident = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 1_700_000_000,
            },
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 1_700_000_060,
            },
        ];
        assert!(matches!(
            synthesize_dense_track(&coincident, None),
            Err(TrackError::DegenerateGeometry)
        ));

        // 时间间隔异常巨大 -> 触发样本上限保护。
        let too_long = vec![
            SparseNode {
                latitude: 30.837721,
                longitude: 121.518181,
                timestamp: 0,
            },
            SparseNode {
                latitude: 30.844000,
                longitude: 121.525000,
                timestamp: 300_000,
            },
            SparseNode {
                latitude: 30.850000,
                longitude: 121.532000,
                timestamp: 600_000,
            },
        ];
        assert!(matches!(
            synthesize_dense_track(&too_long, None),
            Err(TrackError::TrackTooLong { .. })
        ));
    }

    #[test]
    fn sensor_noise_stays_within_configured_amplitude() {
        let waypoints = typical_waypoints();
        let clean = synthesize_dense_track(
            &waypoints,
            Some(SynthesisConfig {
                gps_noise_meters: 0.0,
                random_seed: 2024,
                ..SynthesisConfig::default()
            }),
        )
        .unwrap();
        let noisy = synthesize_dense_track(
            &waypoints,
            Some(SynthesisConfig {
                gps_noise_meters: 1.2,
                random_seed: 2024,
                ..SynthesisConfig::default()
            }),
        )
        .unwrap();

        assert_eq!(clean.len(), noisy.len());
        let mut max_deviation: f64 = 0.0;
        for (clean_node, noisy_node) in clean.iter().zip(noisy.iter()) {
            // 噪声只影响坐标，不影响时间线。
            assert_eq!(clean_node.timestamp, noisy_node.timestamp);
            let deviation = haversine_m(
                clean_node.lat,
                clean_node.lng,
                noisy_node.lat,
                noisy_node.lng,
            );
            max_deviation = max_deviation.max(deviation);
            // 振幅钳制 + 6 位小数舍入误差。
            assert!(
                deviation <= 1.2 + 0.15,
                "GPS 漂移 {} m 超出配置振幅",
                deviation
            );
        }
        assert!(
            max_deviation > 0.2,
            "未观测到有效的 GPS 漂移噪声（最大偏移 {} m）",
            max_deviation
        );

        // 锚点（打卡点）坐标必须绝对精确。
        for waypoint in &waypoints {
            let node = output_at_timestamp(&noisy, waypoint.timestamp).unwrap();
            assert!((node.lat - waypoint.latitude).abs() < 1e-6);
            assert!((node.lng - waypoint.longitude).abs() < 1e-6);
        }
    }

    #[test]
    fn custom_cadence_range_is_respected() {
        let config = SynthesisConfig {
            cadence_min_spm: 160.0,
            cadence_max_spm: 170.0,
            ..SynthesisConfig::default()
        };
        let track = synthesize_dense_track(&typical_waypoints(), Some(config)).unwrap();
        assert!(track
            .iter()
            .all(|node| (160.0..=170.0).contains(&node.cadence)));
    }

    #[test]
    fn custom_sample_period_changes_density() {
        let config = SynthesisConfig {
            sample_period_sec: 2.0,
            ..SynthesisConfig::default()
        };
        let track = synthesize_dense_track(&typical_waypoints(), Some(config)).unwrap();
        // 三段 Δt 分别为 95/105/130 s，按 2 s 周期四舍五入得 48/53/65 个区间。
        assert_eq!(track.len(), 48 + 53 + 65 + 1);
    }

    #[test]
    fn serde_round_trip_and_partial_config() {
        let track = synthesize_dense_track(&typical_waypoints(), None).unwrap();
        let json = serde_json::to_string(&track).unwrap();
        let decoded: Vec<DensePathNode> = serde_json::from_str(&json).unwrap();
        assert_eq!(track, decoded);

        // 配置支持缺省字段反序列化（serde default）。
        let partial: SynthesisConfig =
            serde_json::from_str(r#"{"sample_period_sec": 2.0}"#).unwrap();
        assert_eq!(partial.sample_period_sec, 2.0);
        assert_eq!(partial.cadence_min_spm, 155.0);
        assert_eq!(partial.cadence_max_spm, 175.0);
        assert_eq!(partial.gps_noise_meters, 0.8);
    }
}
