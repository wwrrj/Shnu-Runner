#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""本地模拟场景：用户指定操场的胶囊形跑道与连续变道。

几何依据：用户标注 + Esri 卫星图可见红色跑道，OSM way 548938306 仅用于
定位运动场，不能将其带凸出设施的多边形边界当成跑道。
下面两个弯道圆心为卫星图与 OSM 弧段拟合近似，非测绘级车道中心线。
无网络、无账号、无上报。用于可视化与算法测试，明确标记为合成数据。
"""
import math

EARTH_RADIUS_M = 6371008.8
SOUTH_CENTER_WGS84 = (30.837202493147075, 121.51195607864999)
NORTH_CENTER_WGS84 = (30.837936433350198, 121.51163579947182)
REFERENCE_RADIUS_M = 40.5
LANE_WIDTH_M = 1.22
# 以朝向北弯道的局部方向为前方，右侧直道向北，整体逆时针绕跑。
# 车道编号是模拟相对编号，不代表实际跑道官方编号。
MIN_RADIUS_M = 37.0
MAX_RADIUS_M = 44.8


def make_frame():
    lat0 = (NORTH_CENTER_WGS84[0] + SOUTH_CENTER_WGS84[0]) * 0.5
    lng0 = (NORTH_CENTER_WGS84[1] + SOUTH_CENTER_WGS84[1]) * 0.5
    kx = EARTH_RADIUS_M * math.pi / 180.0 * math.cos(math.radians(lat0))
    ky = EARTH_RADIUS_M * math.pi / 180.0
    dx = (NORTH_CENTER_WGS84[1] - SOUTH_CENTER_WGS84[1]) * kx
    dy = (NORTH_CENTER_WGS84[0] - SOUTH_CENTER_WGS84[0]) * ky
    length = math.hypot(dx, dy)
    return {"lat0": lat0, "lng0": lng0, "kx": kx, "ky": ky,
            "axis": (dx / length, dy / length), "right": (dy / length, -dx / length),
            "straight_length_m": length}


FRAME = make_frame()
STRAIGHT_LENGTH_M = FRAME["straight_length_m"]
REFERENCE_LAP_M = 2.0 * STRAIGHT_LENGTH_M + 2.0 * math.pi * REFERENCE_RADIUS_M


def from_local(right, forward):
    ux, uy = FRAME["axis"]
    rx, ry = FRAME["right"]
    x, y = right * rx + forward * ux, right * ry + forward * uy
    return (FRAME["lat0"] + y / FRAME["ky"], FRAME["lng0"] + x / FRAME["kx"])


def to_local(point):
    x = (point[1] - FRAME["lng0"]) * FRAME["kx"]
    y = (point[0] - FRAME["lat0"]) * FRAME["ky"]
    return (x * FRAME["right"][0] + y * FRAME["right"][1],
            x * FRAME["axis"][0] + y * FRAME["axis"][1])


def capsule_point(progress_m, radius_m):
    """按参考弧长参数绕胶囊；起点为东直道中点，前进方向朝北。"""
    half = STRAIGHT_LENGTH_M * 0.5
    s = progress_m % REFERENCE_LAP_M
    arc = math.pi * REFERENCE_RADIUS_M
    if s < half:
        return from_local(radius_m, s)
    s -= half
    if s < arc:
        angle = s / REFERENCE_RADIUS_M
        return from_local(radius_m * math.cos(angle), half + radius_m * math.sin(angle))
    s -= arc
    if s < STRAIGHT_LENGTH_M:
        return from_local(-radius_m, half - s)
    s -= STRAIGHT_LENGTH_M
    if s < arc:
        angle = math.pi + s / REFERENCE_RADIUS_M
        return from_local(radius_m * math.cos(angle), -half + radius_m * math.sin(angle))
    s -= arc
    return from_local(radius_m, -half + s)


def band_radius(point):
    """点到胶囊中轴线段的距离，用于判定是否仍在红色跑道近似带内。"""
    right, forward = to_local(point)
    over = max(abs(forward) - STRAIGHT_LENGTH_M * 0.5, 0.0)
    return math.hypot(right, over)


def smootherstep(value):
    u = min(1.0, max(0.0, value))
    return u * u * u * (10.0 + u * (-15.0 + 6.0 * u))


def lane_schedule(required_progress_m):
    """变道集中在直道，约 32~42 m 完成，圈间保持不同道位。"""
    changes = []
    # 变道只在直道内完成；弯道固定道位。38~44m 是影像拟合跑道带内
    # 的模拟半径，不是官方车道编号。交汇处允许短暂重合，不强求处处分离。
    east_straight = [
        (3.0, 32.0, 44.0),
        (REFERENCE_LAP_M + 5.0, 32.0, 39.0),
        (2.0 * REFERENCE_LAP_M + 5.0, 32.0, 42.0),
    ]
    west_start = STRAIGHT_LENGTH_M * 0.5 + math.pi * REFERENCE_RADIUS_M + 8.0
    west_targets = [38.0, 44.0, 39.0, 43.0, 40.0]
    events = [(start, duration, target) for start, duration, target in east_straight]
    for lap in range(int(required_progress_m / REFERENCE_LAP_M) + 2):
        start = lap * REFERENCE_LAP_M + west_start
        if start < required_progress_m:
            events.append((start, 42.0, west_targets[lap % len(west_targets)]))
    events.sort(key=lambda item: item[0])
    for start, duration, target in events:
        if start + duration > required_progress_m:
            continue
        changes.append({"start_progress_m": start, "end_progress_m": start + duration,
                        "target_radius_m": target})
    return changes


def radius_at(progress_m, changes):
    radius = REFERENCE_RADIUS_M
    for event in changes:
        start, end = event["start_progress_m"], event["end_progress_m"]
        if progress_m <= start:
            break
        next_radius = event["target_radius_m"]
        if progress_m < end:
            return radius + (next_radius - radius) * smootherstep((progress_m - start) / (end - start))
        radius = next_radius
    return radius


def build_stadium_section(p4_wgs, preceding_end_wgs, remaining_m, distance_fn):
    """P4→东侧已存在道路→跑道东侧入口→胶囊跑圈，累计到 remaining_m 截止。"""
    # 按用户白线在已生成卫星图上配准：绕环岛南侧、沿道路到东侧入口，
    # 再向南绕过凸出设施后折向北并入跑道。不是从入口斜切到跑道中部。
    # 控制点为影像近似，不代表实测门禁/围栏位置。
    entry = capsule_point(0.0, REFERENCE_RADIUS_M)
    access = [preceding_end_wgs, p4_wgs,
              (30.837546049, 121.513151710),
              (30.837522232, 121.513113303),
              (30.837513072, 121.513066362),
              (30.837513072, 121.513010885),
              (30.837524064, 121.512968211),
              (30.837546049, 121.512929804),
              (30.837562538, 121.512882863),
              (30.837568034, 121.512833787),
              (30.837564370, 121.512782578),
              (30.837553377, 121.512724968),
              (30.837533225, 121.512665225),
              (30.837514904, 121.512607614),
              (30.837496584, 121.512554272),
              (30.837474599, 121.512507330),
              (30.837448950, 121.512488127),
              (30.837410477, 121.512481726),
              (30.837373836, 121.512462522),
              (30.837353683, 121.512430517),
              (30.837346355, 121.512398511),
              (30.837351851, 121.512364372),
              (30.837372004, 121.512338767),
              (30.837414141, 121.512311029),
              (30.837463607, 121.512285425),
              (30.837511240, 121.512261954),
              (30.837562538, 121.512236349),
              (30.837612003, 121.512217146),
              (30.837661468, 121.512195809), entry]
    access_length = sum(distance_fn(a, b) for a, b in zip(access, access[1:]))
    budget = remaining_m - access_length
    if budget <= 0:
        raise ValueError("目标里程不足以抵达操场")
    changes = lane_schedule(budget * 1.1)
    points = list(access)
    travelled, progress = 0.0, 0.0
    lap_boundaries = []
    # 参考参数每步 1m，按实际空间长度累计；各圈道位不同，实际圈长也不同。
    next_lap = REFERENCE_LAP_M
    while travelled < budget:
        previous = points[-1]
        progress += 1.0
        point = capsule_point(progress, radius_at(progress, changes))
        step_length = distance_fn(previous, point)
        if travelled + step_length > budget:
            f = (budget - travelled) / step_length
            point = (previous[0] + (point[0] - previous[0]) * f,
                     previous[1] + (point[1] - previous[1]) * f)
            progress -= 1.0 - f
            step_length = budget - travelled
        travelled += step_length
        points.append(point)
        if progress >= next_lap:
            lap_boundaries.append({"lap": len(lap_boundaries) + 1,
                                   "distance_after_entry_m": round(travelled, 3),
                                   "reference_progress_m": next_lap})
            next_lap += REFERENCE_LAP_M
    complete_changes = []
    for event in changes:
        if event["end_progress_m"] > progress:
            continue
        old_radius = radius_at(event["start_progress_m"], changes)
        complete_changes.append({**event, "from_radius_m": old_radius,
                                 "lateral_shift_m": round(event["target_radius_m"] - old_radius, 2)})
    return points, {
        "kind": "capsule_running_track",
        "synthetic": True,
        "geometry_source": "用户圈定与卫星影像可见跑道，弯道圆心拟合近似；非官方测绘车道",
        "osm_pitch_way": 548938306,
        "north_center_wgs84": NORTH_CENTER_WGS84,
        "south_center_wgs84": SOUTH_CENTER_WGS84,
        "straight_length_m": round(STRAIGHT_LENGTH_M, 3),
        "reference_radius_m": REFERENCE_RADIUS_M,
        "reference_lap_length_m": round(REFERENCE_LAP_M, 3),
        "track_band_radius_m": [MIN_RADIUS_M, MAX_RADIUS_M],
        "lane_radius_observed_m": [round(min(radius_at(i, changes) for i in range(int(progress) + 1)), 2),
                                   round(max(radius_at(i, changes) for i in range(int(progress) + 1)), 2)],
        "simulated_lane_width_m": LANE_WIDTH_M,
        "entry_wgs84": entry,
        "access_polyline_wgs84": access,
        "access_length_m": round(access_length, 3),
        "access_note": "按用户白线配准：环岛南侧→东侧入口→向南绕设施→向北并入跑道；门禁与围栏需实地确认",
        "access_source": "用户白色画笔标注配准到 Esri 卫星底图（近似）",
        "running_length_m": round(travelled, 3),
        "completed_laps": len(lap_boundaries),
        "partial_lap_fraction": round(progress / REFERENCE_LAP_M - len(lap_boundaries), 4),
        "lap_boundaries": lap_boundaries,
        "lane_changes": complete_changes,
        "lane_change_model": "直道内五次平滑阶跃横移，32~42m完成；弯道维持道位；无坐标跳变",
        "final_progress_m": progress,
        "entry_distance_after_p4_m": round(access_length, 3),
    }
