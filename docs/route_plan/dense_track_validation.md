# 稠密轨迹端到端校验报告

> 本文件由 `validate_dense_track.py` 自动生成。数据链路：
> `plan_route.py`（OSRM 真实路网 + Overpass 障碍物）→ `route_plan.json#sparse_waypoints`
> → `path_synthesizer::synthesize_dense_track` → `dense_track_sample.json` → 本校验。
> 全程仅使用模拟数据，未调用任何学校接口、未使用任何真实账号。

## 结论：通过（PASS）

## 1. 稠密轨迹基本指标
- 稀疏锚点数：177；稠密轨迹点数：821
- 时间戳严格递增：True
- 相邻间隔：均值 914.6 ms（1 Hz 目标），范围 817~1457 ms
- 首尾时间戳与 sparse_waypoints 对齐：首 True，尾 True
- 平均速度：2.650 m/s

## 2. 锚点保真
- 缺失锚点：0 个
- 锚点坐标最大偏差：0.000 m（锚点应精确经过打卡点/转向点）

## 3. 几何与里程
- 稠密轨迹长度：1993.4 m
- route_plan 总里程：2000.0 m，偏差 -0.33%

## 4. 防穿墙 / 穿水校验
- 障碍物：建筑/水域面 16 个，围墙/水线 3 个，桥面 9 条
- **硬穿越次数：0**（要求 0）
- 无
- 桥面豁免：12 处（OSM 水域多边形与 bridge=yes 桥面重叠，桥面通行合理）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 299：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 300：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 301：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 302：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 303：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 304：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 305：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 306：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 307：桥面通行（bridge_over_water）
- way 548938825（{'natural': 'water', 'water': 'lake'}）段 308：桥面通行（bridge_over_water）

## 5. 速度与步频
- speed 全部位于 [0, 12] m/s：True
- cadence 全部位于默认 [155, 175] SPM：True
- 物理瞬时速度（相邻点空间距离/时间差）最大 3.33 m/s（第 136 段，阈值 8 m/s）：True
  - 该指标用于检测打卡点原始坐标与 OSRM 路网吸附点偏差导致的横向跳变。

## 6. 操场跑道带检查
- 稠密点到胶囊中轴线段的距离范围：37.45–44.52 m，未越出拟合跑道带：True
- 跑道带来自用户标注与卫星影像拟合，不是官方测绘车道边界。
- 入口接驳按用户白线配准，门禁、围栏与临时障碍仍需实地确认。

## 复现
```powershell
cargo run --manifest-path src-tauri/Cargo.toml --release --offline --example synthesize_planned_route
C:\Python314\python.exe docs\route_plan\validate_dense_track.py
```
