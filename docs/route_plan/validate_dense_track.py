#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""端到端校验稠密轨迹：docs/route_plan/dense_track_sample.json（GCJ-02）

校验内容：
1) 时间戳严格递增、1 Hz 密度、首尾时间戳与 sparse_waypoints 对齐；
2) 每个 sparse_waypoints 锚点在稠密轨迹中按时间戳出现且坐标一致；
3) 稠密轨迹长度与 route_plan.json 总里程偏差合理；
4) 稠密轨迹转 WGS84 后与 OSM 建筑/围墙/水域逐段相交校验（桥面豁免），硬穿越必须为 0；
5) speed / cadence 数值合理性。

只读本地文件与公开 OSM Overpass API（用于障碍物），不涉及任何账号或学校接口。
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import plan_route as pr  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
DENSE_PATH = os.path.join(HERE, "dense_track_sample.json")
ROUTE_PATH = os.path.join(HERE, "route_plan.json")
REPORT_PATH = os.path.join(HERE, "dense_track_validation.md")


def main():
    with open(ROUTE_PATH, encoding="utf-8") as handle:
        route = json.load(handle)
    with open(DENSE_PATH, encoding="utf-8") as handle:
        dense_file = json.load(handle)
    nodes = dense_file["nodes"]
    sparse = route["sparse_waypoints"]

    # 1) 时间戳与密度
    strictly_increasing = all(
        nodes[i]["timestamp"] < nodes[i + 1]["timestamp"] for i in range(len(nodes) - 1)
    )
    deltas = [nodes[i + 1]["timestamp"] - nodes[i]["timestamp"] for i in range(len(nodes) - 1)]
    mean_dt = sum(deltas) / len(deltas)
    min_dt, max_dt = min(deltas), max(deltas)
    first_ts_ok = nodes[0]["timestamp"] == sparse[0]["timestamp"]
    last_ts_ok = nodes[-1]["timestamp"] == sparse[-1]["timestamp"]

    # 2) 稀疏锚点在稠密轨迹中的出现与坐标一致性
    dense_by_ts = {node["timestamp"]: node for node in nodes}
    missing_anchors = []
    anchor_deviation = 0.0
    for item in sparse:
        node = dense_by_ts.get(item["timestamp"])
        if node is None:
            missing_anchors.append(item["timestamp"])
            continue
        deviation = pr.haversine_m(
            (item["latitude"], item["longitude"]),
            (node["lat"], node["lng"]),
        )
        anchor_deviation = max(anchor_deviation, deviation)

    # 3) 稠密轨迹长度
    dense_wgs = [pr.gcj02_to_wgs84(node["lat"], node["lng"]) for node in nodes]
    dense_length = pr.polyline_length(dense_wgs)
    length_deviation_pct = (dense_length - route["total_distance_m"]) / route["total_distance_m"] * 100.0

    # 4) 障碍物相交校验（复用 plan_route 的走廊障碍物数据与桥面豁免规则）
    lats = [point[0] for point in dense_wgs]
    lngs = [point[1] for point in dense_wgs]
    bounds = (min(lats) - 0.002, min(lngs) - 0.002, max(lats) + 0.002, max(lngs) + 0.002)
    obstacles = pr.fetch_obstacles(bounds)
    crossings, waived = pr.validate_no_crossing(dense_wgs, obstacles)

    # 5) speed / cadence
    speeds = [node["speed"] for node in nodes]
    cadences = [node["cadence"] for node in nodes]
    speed_ok = all(0.0 <= speed <= 12.0 for speed in speeds)
    cadence_ok = all(155.0 <= cadence <= 175.0 for cadence in cadences)
    mean_speed = sum(speeds) / len(speeds)

    # 6) 物理瞬时速度（相邻点空间距离 / 时间差）：用来发现打卡点附近的横向跳变尖峰。
    instant_speeds = []
    for index in range(len(nodes) - 1):
        delta_sec = (nodes[index + 1]["timestamp"] - nodes[index]["timestamp"]) / 1000.0
        if delta_sec <= 0:
            continue
        distance = pr.haversine_m(
            (nodes[index]["lat"], nodes[index]["lng"]),
            (nodes[index + 1]["lat"], nodes[index + 1]["lng"]),
        )
        instant_speeds.append((distance / delta_sec, index))
    max_instant, max_instant_index = max(instant_speeds, key=lambda item: item[0])
    physical_speed_ok = max_instant < 8.0

    # 7) 操场段不能因插值或噪声越出拟合跑道带；不把入口接驳误当跑圈段。
    import stadium_track
    stadium = route.get("stadium_track")
    track_band_ok = True
    track_radii = []
    if stadium:
        entry_timestamp = route["meta"]["start_timestamp_ms"] + int(round(
            stadium["entry_distance_m"] / (route["total_distance_m"] / route["total_duration_s"]) * 1000
        ))
        track_radii = [stadium_track.band_radius(point)
                       for node, point in zip(nodes, dense_wgs)
                       if node["timestamp"] >= entry_timestamp + 1000]
        low, high = stadium["track_band_radius_m"]
        track_band_ok = bool(track_radii) and all(low <= radius <= high for radius in track_radii)
    band_summary = (f"{min(track_radii):.2f}–{max(track_radii):.2f} m，未越出拟合跑道带：{track_band_ok}"
                    if track_radii else "未提供操场段")

    crossing_lines = "\n".join(
        f"- way {item['way_id']}（{item['tags']}）段 {item['segment_index']}：{item['at']}"
        for item in crossings
    ) or "- 无"
    waived_lines = "\n".join(
        f"- way {item['way_id']}（{item['tags']}）段 {item['segment_index']}：桥面通行（{item['reason']}）"
        for item in waived[:10]
    ) or "- 无"

    passed = (
        strictly_increasing
        and first_ts_ok
        and last_ts_ok
        and not missing_anchors
        and length_deviation_pct.__abs__() < 8.0
        and len(crossings) == 0
        and speed_ok
        and cadence_ok
        and physical_speed_ok
        and track_band_ok
        and anchor_deviation < 0.15
    )

    report = f"""# 稠密轨迹端到端校验报告

> 本文件由 `validate_dense_track.py` 自动生成。数据链路：
> `plan_route.py`（OSRM 真实路网 + Overpass 障碍物）→ `route_plan.json#sparse_waypoints`
> → `path_synthesizer::synthesize_dense_track` → `dense_track_sample.json` → 本校验。
> 全程仅使用模拟数据，未调用任何学校接口、未使用任何真实账号。

## 结论：{"通过（PASS）" if passed else "不通过（FAIL）"}

## 1. 稠密轨迹基本指标
- 稀疏锚点数：{len(sparse)}；稠密轨迹点数：{len(nodes)}
- 时间戳严格递增：{strictly_increasing}
- 相邻间隔：均值 {mean_dt:.1f} ms（1 Hz 目标），范围 {min_dt}~{max_dt} ms
- 首尾时间戳与 sparse_waypoints 对齐：首 {first_ts_ok}，尾 {last_ts_ok}
- 平均速度：{mean_speed:.3f} m/s

## 2. 锚点保真
- 缺失锚点：{len(missing_anchors)} 个
- 锚点坐标最大偏差：{anchor_deviation:.3f} m（锚点应精确经过打卡点/转向点）

## 3. 几何与里程
- 稠密轨迹长度：{dense_length:.1f} m
- route_plan 总里程：{route['total_distance_m']} m，偏差 {length_deviation_pct:+.2f}%

## 4. 防穿墙 / 穿水校验
- 障碍物：建筑/水域面 {len(obstacles['polygons'])} 个，围墙/水线 {len(obstacles['lines'])} 个，桥面 {len(obstacles['bridges'])} 条
- **硬穿越次数：{len(crossings)}**（要求 0）
{crossing_lines}
- 桥面豁免：{len(waived)} 处（OSM 水域多边形与 bridge=yes 桥面重叠，桥面通行合理）
{waived_lines}

## 5. 速度与步频
- speed 全部位于 [0, 12] m/s：{speed_ok}
- cadence 全部位于默认 [155, 175] SPM：{cadence_ok}
- 物理瞬时速度（相邻点空间距离/时间差）最大 {max_instant:.2f} m/s（第 {max_instant_index} 段，阈值 8 m/s）：{physical_speed_ok}
  - 该指标用于检测打卡点原始坐标与 OSRM 路网吸附点偏差导致的横向跳变。

## 6. 操场跑道带检查
- 稠密点到胶囊中轴线段的距离范围：{band_summary}
- 跑道带来自用户标注与卫星影像拟合，不是官方测绘车道边界。
- 入口接驳按用户白线配准，门禁、围栏与临时障碍仍需实地确认。

## 复现
```powershell
cargo run --manifest-path src-tauri/Cargo.toml --release --offline --example synthesize_planned_route
C:\\Python314\\python.exe docs\\route_plan\\validate_dense_track.py
```
"""
    with open(REPORT_PATH, "w", encoding="utf-8") as handle:
        handle.write(report)

    print(f"稠密点数：{len(nodes)}，Δt 均值 {mean_dt:.1f} ms（{min_dt}~{max_dt}）")
    print(f"首尾对齐：首 {first_ts_ok} / 尾 {last_ts_ok}；缺失锚点 {len(missing_anchors)}；锚点偏差 {anchor_deviation:.3f} m")
    print(f"轨迹长度 {dense_length:.1f} m，与规划里程偏差 {length_deviation_pct:+.2f}%")
    print(f"障碍物硬穿越 {len(crossings)} 次，桥面豁免 {len(waived)} 处")
    print(f"speed 合理={speed_ok}，cadence 合理={cadence_ok}")
    print(f"物理瞬时速度最大 {max_instant:.2f} m/s（阈值 8）：{physical_speed_ok}")
    print(f"结论：{'通过（PASS）' if passed else '不通过（FAIL）'}")
    print(f"报告：{REPORT_PATH}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
