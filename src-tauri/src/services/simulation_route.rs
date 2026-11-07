//! 本地模拟轨迹与上报轨迹合成服务。
//!
//! 读取编译期打包的 `docs/route_plan/route_plan.json` 与
//! `dense_track_sample.json`，支持本地模拟回放及结算上报时的 1Hz 稠密轨迹动态合成。

use serde::{Deserialize, Serialize};
use crate::services::path_synthesizer::{
    synthesize_dense_track, DensePathNode, SparseNode, SynthesisConfig,
};

const ROUTE_JSON: &str = include_str!("../../../docs/route_plan/route_plan.json");
const DENSE_JSON: &str = include_str!("../../../docs/route_plan/dense_track_sample.json");

/// 小程序 `insertFinishRunning` 接口 `data` 数组中的单个轨迹点格式。
/// 对应小程序 `pages/run/index.js` 中 `polyline[0].points` 的 `{ latitude, longitude }`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmittedTrackPoint {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationCheckpoint {
    pub id: String,
    pub name: String,
    pub lat: f64,
    pub lng: f64,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationTrack {
    pub synthetic: bool,
    pub coordinate_system: String,
    pub total_distance_m: f64,
    pub total_duration_s: f64,
    pub entry_elapsed_ms: i64,
    pub checkpoints: Vec<SimulationCheckpoint>,
    pub nodes: Vec<DensePathNode>,
}

#[derive(Debug, Clone, Deserialize)]
struct PlannedWaypoint {
    latitude: f64,
    longitude: f64,
    timestamp: i64,
    #[serde(default)]
    distance_m: f64,
}

#[derive(Debug, Deserialize)]
struct RoutePlan {
    total_distance_m: f64,
    total_duration_s: f64,
    checkpoints: serde_json::Value,
    checkpoint_schedule: serde_json::Value,
    #[serde(default)]
    sparse_waypoints: Vec<PlannedWaypoint>,
    #[serde(default)]
    stadium_track: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct DenseFile {
    nodes: Vec<DensePathNode>,
}

pub fn load_simulation_track() -> Result<SimulationTrack, String> {
    let route: RoutePlan = serde_json::from_str(ROUTE_JSON)
        .map_err(|error| format!("解析本地模拟路线失败: {error}"))?;
    let dense: DenseFile = serde_json::from_str(DENSE_JSON)
        .map_err(|error| format!("解析本地模拟稠密轨迹失败: {error}"))?;

    let mut checkpoints = Vec::with_capacity(4);
    if let Some(object) = route.checkpoints.as_object() {
        for id in ["P1", "P2", "P3", "P4"] {
            if let Some(value) = object.get(id) {
                let gcj = value
                    .get("gcj02")
                    .ok_or_else(|| format!("模拟路线缺少 {id} 的 GCJ-02 坐标"))?;
                checkpoints.push(SimulationCheckpoint {
                    id: id.to_string(),
                    name: value
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(id)
                        .to_string(),
                    lat: gcj
                        .get("lat")
                        .and_then(serde_json::Value::as_f64)
                        .ok_or_else(|| format!("模拟路线 {id}.gcj02.lat 无效"))?,
                    lng: gcj
                        .get("lng")
                        .and_then(serde_json::Value::as_f64)
                        .ok_or_else(|| format!("模拟路线 {id}.gcj02.lng 无效"))?,
                    timestamp: route
                        .checkpoint_schedule
                        .get(id)
                        .and_then(serde_json::Value::as_object)
                        .and_then(|schedule| schedule.get("timestamp"))
                        .and_then(serde_json::Value::as_i64)
                        .ok_or_else(|| format!("模拟路线缺少 {id} 时间戳"))?,
                });
            }
        }
    }

    let entry_distance_m = route
        .stadium_track
        .get("entry_distance_m")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(1017.5);
    let entry_elapsed_ms = if route.total_distance_m > 0.0 {
        ((entry_distance_m / route.total_distance_m) * route.total_duration_s * 1000.0)
            .round()
            .clamp(0.0, route.total_duration_s * 1000.0) as i64
    } else {
        0
    };

    Ok(SimulationTrack {
        synthetic: true,
        coordinate_system: "GCJ-02（本地合成数据）".to_string(),
        total_distance_m: route.total_distance_m,
        total_duration_s: route.total_duration_s,
        entry_elapsed_ms,
        checkpoints,
        nodes: dense.nodes,
    })
}

fn haversine_m(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    const EARTH_RADIUS_M: f64 = 6_371_008.8;
    let phi1 = lat1.to_radians();
    let phi2 = lat2.to_radians();
    let dphi = (lat2 - lat1).to_radians();
    let dlambda = (lng2 - lng1).to_radians();
    let a = (dphi * 0.5).sin().powi(2)
        + phi1.cos() * phi2.cos() * (dlambda * 0.5).sin().powi(2);
    2.0 * EARTH_RADIUS_M * a.sqrt().min(1.0).asin()
}

fn round6(val: f64) -> f64 {
    (val * 1_000_000.0).round() / 1_000_000.0
}

/// 生成供 `insertFinishRunning` 提交的轨迹点序列（`[{"latitude": ..., "longitude": ...}]`）。
///
/// * 按本次跑步时长 `duration_sec` 与目标里程 `distance_km` 动态缩放稀疏航点时间线并调用
///   [`synthesize_dense_track`] 生成带 OU 传感器漂移与 AR-1 配速微波动的连续轨迹；
/// * 严格保证相邻两点间距离 `0 < d <= 6.5m`（满足小程序 `checkDistance < 35m` 与 `ddistance <= 0.007km` 的过滤阈值）。
pub fn synthesize_submission_track(
    duration_sec: u32,
    distance_km: f64,
    seed_hint: u64,
) -> Result<Vec<SubmittedTrackPoint>, String> {
    let route: RoutePlan = serde_json::from_str(ROUTE_JSON)
        .map_err(|error| format!("解析规划路线失败: {error}"))?;

    if route.sparse_waypoints.len() < 2 {
        return Err("规划路线缺少稀疏航点数据".to_string());
    }

    let duration_s = (duration_sec.max(60) as f64).min(3600.0);
    let target_distance_m = (distance_km.clamp(0.5, 10.0)) * 1000.0;

    // 保留至少到 P4 之后进入操场的航点（保证 4 个必经打卡点全部在轨迹上）
    let min_keep_m = 1050.0_f64.max(target_distance_m.min(route.total_distance_m));
    let mut selected: Vec<PlannedWaypoint> = route
        .sparse_waypoints
        .iter()
        .filter(|wp| wp.distance_m <= min_keep_m + 1e-3)
        .cloned()
        .collect();
    if selected.len() < 2 {
        selected = route.sparse_waypoints.clone();
    }

    let base_start = selected.first().unwrap().timestamp;
    let base_end = selected.last().unwrap().timestamp;
    let base_span = (base_end - base_start).max(1) as f64;
    let target_span_ms = duration_s * 1000.0;

    let mut sparse_nodes: Vec<SparseNode> = Vec::with_capacity(selected.len());
    for (idx, wp) in selected.iter().enumerate() {
        let ratio = (wp.timestamp - base_start) as f64 / base_span;
        let mut ts = base_start + (ratio * target_span_ms).round() as i64;
        if let Some(prev) = sparse_nodes.last() {
            if ts <= prev.timestamp {
                ts = prev.timestamp + 100;
            }
        }
        sparse_nodes.push(SparseNode {
            latitude: wp.latitude,
            longitude: wp.longitude,
            timestamp: if idx == 0 { base_start } else { ts },
        });
    }

    // 自适应采样周期，使平均步长控制在 ~3.0m 以内（远低于小程序 7m 阈值）
    let avg_speed_mps = min_keep_m / duration_s;
    let sample_period_sec = (3.0 / avg_speed_mps.max(0.5)).clamp(0.25, 1.0);

    let config = SynthesisConfig {
        sample_period_sec,
        cadence_min_spm: 155.0,
        cadence_max_spm: 175.0,
        gps_noise_meters: 0.8,
        speed_fluctuation: 0.06,
        random_seed: 0x5EED_2024_0BAD_F00D ^ seed_hint.wrapping_mul(0x9E37_79B9_7F4A_7C15),
    };

    let dense = synthesize_dense_track(&sparse_nodes, Some(config))
        .map_err(|e| format!("稠密轨迹合成失败: {e}"))?;

    // 转换为小程序要求的 { latitude, longitude }，并确保相邻点 0 < dist <= 6.5m
    const MAX_STEP_M: f64 = 6.5;
    let mut points: Vec<SubmittedTrackPoint> = Vec::with_capacity(dense.len());
    for node in dense {
        let candidate = SubmittedTrackPoint {
            latitude: round6(node.lat),
            longitude: round6(node.lng),
        };
        if let Some(prev) = points.last().cloned() {
            let dist = haversine_m(
                prev.latitude,
                prev.longitude,
                candidate.latitude,
                candidate.longitude,
            );
            if dist < 0.05 {
                // 跳过完全重合的点（小程序 checkDistance 要求 l > 0）
                continue;
            }
            if dist > MAX_STEP_M {
                let subdivisions = (dist / MAX_STEP_M).ceil() as usize;
                for step in 1..subdivisions {
                    let frac = step as f64 / subdivisions as f64;
                    let interp = SubmittedTrackPoint {
                        latitude: round6(prev.latitude + (candidate.latitude - prev.latitude) * frac),
                        longitude: round6(
                            prev.longitude + (candidate.longitude - prev.longitude) * frac,
                        ),
                    };
                    if let Some(last_pt) = points.last() {
                        if (last_pt.latitude - interp.latitude).abs() > 1e-7
                            || (last_pt.longitude - interp.longitude).abs() > 1e-7
                        {
                            points.push(interp);
                        }
                    }
                }
            }
        }
        points.push(candidate);
    }

    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::{haversine_m, load_simulation_track, synthesize_submission_track};

    #[test]
    fn bundled_simulation_track_is_local_and_non_empty() {
        let track = load_simulation_track().expect("本地模拟轨迹应可解析");
        assert!(track.synthetic);
        assert!(!track.nodes.is_empty());
        assert_eq!(track.checkpoints.len(), 4);
        assert!(track.total_distance_m > 1_900.0);
        assert!(track.total_duration_s > 700.0);
        assert!(track.entry_elapsed_ms > 0 && track.entry_elapsed_ms < 750_000);
    }

    #[test]
    fn submission_track_satisfies_mini_program_distance_constraints() {
        let points = synthesize_submission_track(750, 2.0, 42).expect("应成功生成上报轨迹");
        assert!(points.len() > 600, "轨迹点数应接近 1Hz 采样密度");
        for pair in points.windows(2) {
            let d = haversine_m(
                pair[0].latitude,
                pair[0].longitude,
                pair[1].latitude,
                pair[1].longitude,
            );
            assert!(d > 0.0, "相邻轨迹点距离必须大于 0");
            assert!(
                d <= 7.0,
                "相邻轨迹点距离 {d:.3}m 超过小程序 7m (0.007km) 阈值"
            );
        }
    }
}
