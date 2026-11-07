#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""SHNU 校园跑步路线规划（开发期工具，不集成进客户端）

用公开地图 API（FOSSGIS OSRM 步行路由 + OpenStreetMap Overpass）在真实地图上
规划一条合理跑步路径：
  1) 按客户端打卡顺序 P1 -> P2 -> P3 -> P4 走真实校园道路；
  2) 打卡终点 P4 不是结束点：继续绕体育场（足球场/篮球场/体育馆）周边真实
     service 路跑一圈，补足到默认 2.0 km；
  3) 全程禁止穿越建筑物 / 围墙 / 水域，脚本内置线段-多边形相交校验；
  4) 输出 WGS84 与 GCJ-02 双坐标（OSM 校验用 WGS84，客户端/学校接口与
     path_synthesizer 的 SparseNode 用 GCJ-02），以及供 Rust 稠密轨迹合成器
     使用的 sparse_waypoints。

只在开发期运行，无任何账号/学校接口调用。全部数据来自 OpenStreetMap。
用法：
  python docs/route_plan/plan_route.py            # 使用缓存（首次运行会联网）
  python docs/route_plan/plan_route.py --refresh  # 强制重新请求地图 API
"""
import hashlib
import json
import math
import os
import sys
import time
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone

OUT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT_DIR = os.path.dirname(os.path.dirname(OUT_DIR))
CACHE_DIR = os.path.join(OUT_DIR, "cache")

UA = "shnu-route-planner/1.0 (dev-time route planning; public OSM APIs only; no account)"

# ---------------------------------------------------------------------------
# 规划参数（与客户端默认配置对齐：2.0 km / 12:30 = 750 s）
# ---------------------------------------------------------------------------
TARGET_DISTANCE_M = 2000.0
TARGET_DURATION_S = 750.0
START_DATETIME = datetime(2026, 11, 7, 8, 0, 0, tzinfo=timezone(timedelta(hours=8)))
START_TS_MS = int(START_DATETIME.timestamp() * 1000)

# 客户端 src/main.ts 中的 4 个打卡点（GCJ-02，即客户端提交给学校接口的坐标系）。
CHECKPOINTS_GCJ = {
    "P1": {"name": "北侧起点", "lat": 30.837721567871094, "lng": 121.51818147705078},
    "P2": {"name": "东侧弯道", "lat": 30.834883567871294, "lng": 121.52092847705076},
    "P3": {"name": "中心径道", "lat": 30.835872567871354, "lng": 121.51926147705322},
    "P4": {"name": "西南终点", "lat": 30.835306567871091, "lng": 121.51749847705033},
}

# 用户指定操场：胶囊形跑道与渐进变道（仅本地模拟）。
import stadium_track

OSRM_BASE = "https://routing.openstreetmap.de/routed-foot/route/v1/driving"
OVERPASS_MIRRORS = [
    "https://overpass-api.de/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
    "https://overpass.private.coffee/api/interpreter",
]
RETRIES = 4


# ---------------------------------------------------------------------------
# 坐标系转换（GCJ-02 <-> WGS-84，标准实现）
# ---------------------------------------------------------------------------
_A = 6378245.0
_EE = 0.00669342162296594323


def _transform_lat(x, y):
    ret = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * math.sqrt(abs(x))
    ret += (20.0 * math.sin(6.0 * x * math.pi) + 20.0 * math.sin(2.0 * x * math.pi)) * 2.0 / 3.0
    ret += (20.0 * math.sin(y * math.pi) + 40.0 * math.sin(y / 3.0 * math.pi)) * 2.0 / 3.0
    ret += (160.0 * math.sin(y / 12.0 * math.pi) + 320 * math.sin(y * math.pi / 30.0)) * 2.0 / 3.0
    return ret


def _transform_lng(x, y):
    ret = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * math.sqrt(abs(x))
    ret += (20.0 * math.sin(6.0 * x * math.pi) + 20.0 * math.sin(2.0 * x * math.pi)) * 2.0 / 3.0
    ret += (20.0 * math.sin(x * math.pi) + 40.0 * math.sin(x / 3.0 * math.pi)) * 2.0 / 3.0
    ret += (150.0 * math.sin(x / 12.0 * math.pi) + 300.0 * math.sin(x / 30.0 * math.pi)) * 2.0 / 3.0
    return ret


def _out_of_china(lat, lng):
    return not (73.66 < lng < 135.05 and 3.86 < lat < 53.55)


def gcj02_to_wgs84(lat, lng):
    """GCJ-02（火星坐标）-> WGS-84。

    使用迭代反解（12 次）而非单步近似：单步近似往返误差约 2.1 m，迭代后
    往返误差 < 0.01 m，避免点位与 OSM 路网产生系统性偏移。
    """
    if _out_of_china(lat, lng):
        return lat, lng
    wgs_lat, wgs_lng = lat, lng
    for _ in range(12):
        gcj_lat, gcj_lng = wgs84_to_gcj02(wgs_lat, wgs_lng)
        wgs_lat += lat - gcj_lat
        wgs_lng += lng - gcj_lng
    return wgs_lat, wgs_lng


def wgs84_to_gcj02(lat, lng):
    """WGS-84 -> GCJ-02（标准正向公式）。"""
    if _out_of_china(lat, lng):
        return lat, lng
    dlat = _transform_lat(lng - 105.0, lat - 35.0)
    dlng = _transform_lng(lng - 105.0, lat - 35.0)
    radlat = lat / 180.0 * math.pi
    magic = 1 - _EE * math.sin(radlat) ** 2
    sqrtmagic = math.sqrt(magic)
    dlat = (dlat * 180.0) / ((_A * (1 - _EE)) / (magic * sqrtmagic) * math.pi)
    dlng = (dlng * 180.0) / (_A / sqrtmagic * math.cos(radlat) * math.pi)
    return lat + dlat, lng + dlng


# ---------------------------------------------------------------------------
# 几何工具
# ---------------------------------------------------------------------------
def haversine_m(a, b):
    lat1, lng1 = a
    lat2, lng2 = b
    radius = 6371008.8
    phi1, phi2 = math.radians(lat1), math.radians(lat2)
    dphi = math.radians(lat2 - lat1)
    dlambda = math.radians(lng2 - lng1)
    h = math.sin(dphi / 2) ** 2 + math.cos(phi1) * math.cos(phi2) * math.sin(dlambda / 2) ** 2
    return 2 * radius * math.asin(min(1.0, math.sqrt(h)))


def polyline_length(points):
    return sum(haversine_m(points[i], points[i + 1]) for i in range(len(points) - 1))


def cumulative_distances(points):
    cumulative = [0.0]
    for i in range(1, len(points)):
        cumulative.append(cumulative[-1] + haversine_m(points[i - 1], points[i]))
    return cumulative


def interpolate_at_distance(points, cumulative, distance):
    """返回折线上累计距离为 distance 处的 (lat, lng)。"""
    if distance <= 0.0:
        return points[0]
    if distance >= cumulative[-1]:
        return points[-1]
    lo, hi = 0, len(cumulative) - 1
    while lo + 1 < hi:
        mid = (lo + hi) // 2
        if cumulative[mid] <= distance:
            lo = mid
        else:
            hi = mid
    span = cumulative[hi] - cumulative[lo]
    ratio = 0.0 if span <= 1e-9 else (distance - cumulative[lo]) / span
    return (
        points[lo][0] + (points[hi][0] - points[lo][0]) * ratio,
        points[lo][1] + (points[hi][1] - points[lo][1]) * ratio,
    )


def merge_polylines(polylines):
    merged = []
    for points in polylines:
        for point in points:
            if merged and haversine_m(merged[-1], point) < 0.05:
                continue
            merged.append(point)
    return merged


def _orientation(a, b, c):
    value = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
    if abs(value) < 1e-15:
        return 0
    return 1 if value > 0 else 2


def _on_segment(a, b, c):
    return (
        min(a[0], c[0]) - 1e-12 <= b[0] <= max(a[0], c[0]) + 1e-12
        and min(a[1], c[1]) - 1e-12 <= b[1] <= max(a[1], c[1]) + 1e-12
    )


def segments_intersect(p1, p2, q1, q2):
    o1 = _orientation(p1, p2, q1)
    o2 = _orientation(p1, p2, q2)
    o3 = _orientation(q1, q2, p1)
    o4 = _orientation(q1, q2, p2)
    if o1 != o2 and o3 != o4:
        return True
    if o1 == 0 and _on_segment(p1, q1, p2):
        return True
    if o2 == 0 and _on_segment(p1, q2, p2):
        return True
    if o3 == 0 and _on_segment(q1, p1, q2):
        return True
    if o4 == 0 and _on_segment(q1, p2, q2):
        return True
    return False


def point_in_polygon(point, polygon):
    """射线法；polygon 为未闭合的顶点序列（首尾不重复）。"""
    lat, lng = point
    inside = False
    count = len(polygon)
    j = count - 1
    for i in range(count):
        yi, xi = polygon[i]
        yj, xj = polygon[j]
        if (yi > lat) != (yj > lat):
            x_intersect = (xj - xi) * (lat - yi) / (yj - yi) + xi
            if lng < x_intersect:
                inside = not inside
        j = i
    return inside


def segment_hits_polygon(a, b, polygon, tolerance_m=0.5):
    """判断线段 a-b 是否穿过多边形内部（贴边 < tolerance_m 忽略）。"""
    if point_in_polygon(a, polygon) or point_in_polygon(b, polygon):
        return True
    for i in range(len(polygon)):
        p = polygon[i]
        q = polygon[(i + 1) % len(polygon)]
        if segments_intersect(a, b, p, q):
            # 贴边/端点接触视为道路与建筑共用边界，按容差忽略。
            if (
                haversine_m(a, p) < tolerance_m
                or haversine_m(a, q) < tolerance_m
                or haversine_m(b, p) < tolerance_m
                or haversine_m(b, q) < tolerance_m
            ):
                continue
            return True
    return False


# ---------------------------------------------------------------------------
# HTTP（带缓存与重试；仅公开地图 API）
# ---------------------------------------------------------------------------
def _cache_path(key):
    digest = hashlib.sha256(key.encode("utf-8")).hexdigest()[:20]
    return os.path.join(CACHE_DIR, f"{digest}.json")


def http_json(url, refresh=False, data=None, timeout=150):
    os.makedirs(CACHE_DIR, exist_ok=True)
    cache_file = _cache_path(url + "|" + (data or ""))
    if not refresh and os.path.exists(cache_file):
        try:
            with open(cache_file, encoding="utf-8") as handle:
                return json.load(handle)
        except (OSError, ValueError):
            pass
    headers = {"User-Agent": UA, "Accept": "application/json, */*"}
    body = data.encode("utf-8") if data is not None else None
    if body is not None:
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    last_error = None
    for attempt in range(RETRIES):
        try:
            request = urllib.request.Request(url, data=body, headers=headers)
            with urllib.request.urlopen(request, timeout=timeout) as response:
                payload = json.loads(response.read().decode("utf-8"))
            with open(cache_file, "w", encoding="utf-8") as handle:
                json.dump(payload, handle, ensure_ascii=False)
            return payload
        except Exception as exc:  # noqa: BLE001
            last_error = exc
            print(f"  [retry {attempt + 1}/{RETRIES}] {type(exc).__name__}: {exc}")
            time.sleep(1.5 + attempt * 2.0)
    raise RuntimeError(f"请求地图 API 失败：{url} -> {last_error}")


def overpass(query, refresh=False):
    last_error = None
    for mirror in OVERPASS_MIRRORS:
        try:
            payload = http_json(mirror, refresh=refresh, data=urllib.parse.urlencode({"data": query}), timeout=180)
            if payload.get("elements") is not None:
                return payload
            last_error = RuntimeError(f"unexpected payload from {mirror}")
        except RuntimeError as exc:
            last_error = exc
            print(f"  [overpass fallback] {mirror}: {exc}")
    raise RuntimeError(f"所有 Overpass 镜像均失败：{last_error}")


def osrm_route(points_wgs, refresh=False):
    """points_wgs: [(lat, lng), ...]；返回 OSRM 结果（含 polyline 与 steps）。"""
    coords = ";".join(f"{lng:.8f},{lat:.8f}" for lat, lng in points_wgs)
    url = f"{OSRM_BASE}/{coords}?overview=full&geometries=geojson&steps=true"
    payload = http_json(url, refresh=refresh)
    if payload.get("code") != "Ok":
        raise RuntimeError(f"OSRM 路由失败：{payload.get('code')} {payload.get('message')}")
    route = payload["routes"][0]
    return {
        "distance_m": route["distance"],
        "duration_s": route["duration"],
        "polyline": [[c[1], c[0]] for c in route["geometry"]["coordinates"]],
        "waypoints": payload.get("waypoints", []),
        "steps": [
            {
                "name": step.get("name"),
                "distance": step.get("distance"),
                "maneuver": step.get("maneuver", {}).get("type"),
                "location": step.get("maneuver", {}).get("location"),
            }
            for leg in route.get("legs", [])
            for step in leg.get("steps", [])
        ],
    }


# ---------------------------------------------------------------------------
# 地形数据（建筑 / 围墙 / 水域）
# ---------------------------------------------------------------------------
def fetch_obstacles(bounds, refresh=False):
    lat_min, lng_min, lat_max, lng_max = bounds
    bbox = f"{lat_min:.6f},{lng_min:.6f},{lat_max:.6f},{lng_max:.6f}"
    query = f"""
[out:json][timeout:120];
(
  way["building"]({bbox});
  way["barrier"]({bbox});
  way["natural"="water"]({bbox});
  way["waterway"]({bbox});
  way["bridge"]({bbox});
);
out tags geom;
"""
    payload = overpass(query, refresh=refresh)
    obstacles = {"polygons": [], "lines": [], "bridges": []}
    for element in payload.get("elements", []):
        tags = element.get("tags", {})
        geometry = [(node["lat"], node["lon"]) for node in element.get("geometry", [])]
        if len(geometry) < 2:
            continue
        item = {"id": element.get("id"), "tags": tags, "geometry": geometry}
        if tags.get("bridge"):
            # 桥面 / 湖中堤道：OSM 水域多边形通常不会扣除桥面，校验时按桥面豁免。
            obstacles["bridges"].append(item)
        elif tags.get("building") or tags.get("natural") == "water":
            obstacles["polygons"].append(item)
        else:
            obstacles["lines"].append(item)
    return obstacles


def _point_to_segment_m(point, a, b):
    """点到线段的近似距离（米，局部等距投影）。"""
    lat0 = math.radians(point[0])
    kx = 111_320.0 * math.cos(lat0)
    ky = 110_540.0
    px = (point[1] - a[1]) * kx
    py = (point[0] - a[0]) * ky
    bx = (b[1] - a[1]) * kx
    by = (b[0] - a[0]) * ky
    denom = bx * bx + by * by
    if denom <= 1e-9:
        return math.hypot(px, py)
    t = max(0.0, min(1.0, (px * bx + py * by) / denom))
    return math.hypot(px - t * bx, py - t * by)


def _bridge_covered(a, b, bridges, tolerance_m=6.0):
    """判断线段 a-b 是否落在 OSM 桥面/堤道上（水域多边形与桥面重叠属数据现象）。"""
    for bridge in bridges:
        geometry = bridge["geometry"]
        for j in range(len(geometry) - 1):
            if segments_intersect(a, b, geometry[j], geometry[j + 1]):
                return True
            if (
                _point_to_segment_m(a, geometry[j], geometry[j + 1]) < tolerance_m
                or _point_to_segment_m(b, geometry[j], geometry[j + 1]) < tolerance_m
            ):
                return True
    return False


def repeated_edge_length_m(polyline):
    """统计折线中重复经过的边（正反向视为同一边）对应的多走里程。"""
    seen = set()
    repeated = 0.0
    for index in range(len(polyline) - 1):
        a, b = polyline[index], polyline[index + 1]
        key = tuple(
            sorted(
                [
                    (round(a[0], 7), round(a[1], 7)),
                    (round(b[0], 7), round(b[1], 7)),
                ]
            )
        )
        length = haversine_m(a, b)
        if key in seen:
            repeated += length
        else:
            seen.add(key)
    return repeated


def validate_no_crossing(polyline, obstacles):
    """返回 (硬穿越列表, 桥面豁免列表)。水域与桥面重叠视为合法通行。"""
    crossings = []
    waived = []
    for index in range(len(polyline) - 1):
        a, b = polyline[index], polyline[index + 1]
        for polygon in obstacles["polygons"]:
            if segment_hits_polygon(a, b, polygon["geometry"]):
                if polygon["tags"].get("natural") == "water" and _bridge_covered(
                    a, b, obstacles["bridges"]
                ):
                    waived.append(
                        {
                            "reason": "bridge_over_water",
                            "way_id": polygon["id"],
                            "tags": polygon["tags"],
                            "segment_index": index,
                            "at": [a, b],
                        }
                    )
                    continue
                crossings.append(
                    {
                        "type": "polygon",
                        "way_id": polygon["id"],
                        "tags": polygon["tags"],
                        "segment_index": index,
                        "at": [a, b],
                    }
                )
        for line in obstacles["lines"]:
            geometry = line["geometry"]
            for j in range(len(geometry) - 1):
                if segments_intersect(a, b, geometry[j], geometry[j + 1]):
                    if line["tags"].get("waterway") and _bridge_covered(
                        a, b, obstacles["bridges"]
                    ):
                        waived.append(
                            {
                                "reason": "bridge_over_waterway",
                                "way_id": line["id"],
                                "tags": line["tags"],
                                "segment_index": index,
                                "at": [a, b],
                            }
                        )
                        break
                    crossings.append(
                        {
                            "type": "line",
                            "way_id": line["id"],
                            "tags": line["tags"],
                            "segment_index": index,
                            "at": [a, b],
                        }
                    )
                    break
    return crossings, waived


# ---------------------------------------------------------------------------
# 主流程
# ---------------------------------------------------------------------------
def build_route(refresh=False):
    checkpoints_wgs = {
        key: gcj02_to_wgs84(item["lat"], item["lng"]) for key, item in CHECKPOINTS_GCJ.items()
    }
    # 实测 GCJ-02 <-> WGS84 往返误差（迭代反解后应 <0.01 m）
    roundtrip_errors = [
        haversine_m(
            (item["lat"], item["lng"]),
            wgs84_to_gcj02(*gcj02_to_wgs84(item["lat"], item["lng"])),
        )
        for item in CHECKPOINTS_GCJ.values()
    ]

    # 1) 打卡链 P1 -> P2 -> P3 -> P4（真实步行路网）
    leg_specs = [("P1", "P2"), ("P2", "P3"), ("P3", "P4")]
    legs = []
    for start, end in leg_specs:
        result = osrm_route([checkpoints_wgs[start], checkpoints_wgs[end]], refresh=refresh)
        legs.append(
            {
                "from": start,
                "to": end,
                "from_name": CHECKPOINTS_GCJ[start]["name"],
                "to_name": CHECKPOINTS_GCJ[end]["name"],
                "distance_m": round(result["distance_m"], 1),
                "duration_s": round(result["duration_s"], 1),
                "polyline_wgs84": result["polyline"],
                "steps": result["steps"],
            }
        )

    # 2) P4 后进入用户圈定操场，沿胶囊跑道继续跑，精确补足目标里程。
    p4 = checkpoints_wgs["P4"]
    preceding = merge_polylines([leg["polyline_wgs84"] for leg in legs])
    checkpoint_geometry_length = polyline_length(preceding)
    loop_points, stadium = stadium_track.build_stadium_section(
        p4, preceding[-1], TARGET_DISTANCE_M - checkpoint_geometry_length, haversine_m
    )
    stadium["entry_distance_m"] = checkpoint_geometry_length + stadium["access_length_m"]
    loop_leg = {
        "from": "P4", "to": "TRACK_FINISH",
        "from_name": "第四打卡点", "to_name": "操场跑道终点",
        "distance_m": round(polyline_length(loop_points), 3),
        "duration_s": round(polyline_length(loop_points) / (TARGET_DISTANCE_M / TARGET_DURATION_S), 3),
        "duration_source": "模拟跑步时间，非 OSRM 步行估计",
        "polyline_wgs84": loop_points, "steps": [],
    }

    # 3) 拼接完整折线（WGS84）并计算累计距离
    polylines = [leg["polyline_wgs84"] for leg in legs] + [loop_leg["polyline_wgs84"]]
    full_wgs = merge_polylines(polylines)
    cumulative = cumulative_distances(full_wgs)
    total_distance = cumulative[-1]

    # 4) 时间线：总时长 750 s，按累计距离比例分配到每个点；打卡点时间戳随之确定。
    speed = total_distance / TARGET_DURATION_S
    # 打卡距离按实际拼接折线累计，避免 OSRM 汇总取整造成锚点时空偏差。
    checkpoint_dist = {"P1": 0.0}
    for index, key in enumerate(("P2", "P3", "P4"), 1):
        checkpoint_dist[key] = polyline_length(merge_polylines(
            [leg["polyline_wgs84"] for leg in legs[:index]]
        ))
    loop_start_dist = checkpoint_dist["P4"]

    schedule = {}
    for key, distance in checkpoint_dist.items():
        schedule[key] = {
            "name": CHECKPOINTS_GCJ[key]["name"],
            "distance_m": round(distance, 1),
            "elapsed_s": round(distance / speed, 2),
            "timestamp": START_TS_MS + int(round(distance / speed * 1000.0)),
            "gcj02": {"lat": CHECKPOINTS_GCJ[key]["lat"], "lng": CHECKPOINTS_GCJ[key]["lng"]},
            "wgs84": {"lat": checkpoints_wgs[key][0], "lng": checkpoints_wgs[key][1]},
        }

    # 5) 双坐标折线
    full_gcj = [wgs84_to_gcj02(lat, lng) for lat, lng in full_wgs]

    # 6) 供 Rust 合成器使用的稀疏 waypoints（GCJ-02，SparseNode 字段）
    sparse = build_sparse_waypoints(
        full_wgs, cumulative, checkpoint_dist, checkpoints_wgs, schedule, total_distance, speed
    )

    # 7) 障碍物校验（WGS84 折线 vs OSM 建筑/围墙/水域）
    lats = [point[0] for point in full_wgs]
    lngs = [point[1] for point in full_wgs]
    bounds = (min(lats) - 0.002, min(lngs) - 0.002, max(lats) + 0.002, max(lngs) + 0.002)
    obstacles = fetch_obstacles(bounds, refresh=refresh)
    crossings, waived = validate_no_crossing(full_wgs, obstacles)

    # 8) 预览用体育场地块
    sports = fetch_sports(bounds, refresh=refresh)

    return {
        "meta": {
            "purpose": "开发期操场胶囊跑圈模拟（客户端不集成地图 API）",
            "synthetic": True,
            "coordinate_systems": {
                "wgs84": "OSM / OSRM 规划与建筑相交校验使用",
                "gcj02": "客户端打卡点、学校接口与 path_synthesizer SparseNode 使用",
            },
            "target_distance_m": TARGET_DISTANCE_M,
            "target_duration_s": TARGET_DURATION_S,
            "start_datetime": START_DATETIME.isoformat(),
            "start_timestamp_ms": START_TS_MS,
            "gcj02_wgs84_roundtrip_max_m": round(max(roundtrip_errors), 3),
            "average_speed_mps": round(speed, 3),
            "average_pace_min_per_km": round(1000.0 / speed / 60.0, 2),
            "data_sources": {
                "routing": "FOSSGIS OSRM routed-foot（OpenStreetMap 步行路网，无需 key）",
                "geometry": "OpenStreetMap Overpass API（建筑/围墙/水域/场地）",
            },
            "red_line": "仅使用公开地图 API 与模拟数据；未调用学校接口，未使用任何真实账号",
        },
        "checkpoints": {
            key: {
                "name": CHECKPOINTS_GCJ[key]["name"],
                "gcj02": {"lat": CHECKPOINTS_GCJ[key]["lat"], "lng": CHECKPOINTS_GCJ[key]["lng"]},
                "wgs84": {"lat": checkpoints_wgs[key][0], "lng": checkpoints_wgs[key][1]},
            }
            for key in CHECKPOINTS_GCJ
        },
        "legs": legs + [loop_leg],
        "checkpoint_schedule": schedule,
        "total_distance_m": round(total_distance, 1),
        "total_duration_s": TARGET_DURATION_S,
        "loop_start_distance_m": round(loop_start_dist, 1),
        "full_polyline_wgs84": [[round(lat, 7), round(lng, 7)] for lat, lng in full_wgs],
        "full_polyline_gcj02": [[round(lat, 7), round(lng, 7)] for lat, lng in full_gcj],
        "sparse_waypoints": sparse,
        "validation": {
            "obstacle_polygons": len(obstacles["polygons"]),
            "obstacle_lines": len(obstacles["lines"]),
            "bridge_ways": len(obstacles["bridges"]),
            "crossing_count": len(crossings),
            "crossings": crossings[:20],
            "waived_crossing_count": len(waived),
            "waived_crossings": waived[:20],
            "waiver_rule": "OSM 水域多边形与 bridge=yes 桥面/堤道重叠属常见数据现象，桥面通行不计为穿水",
            "repeated_edge_m": round(repeated_edge_length_m(full_wgs), 1),
            "repeated_edge_note": "操场各圈有不同模拟道位，重复边不能代替圈间距离验证",
        },
        "sports_facilities": sports,
        "stadium_track": stadium,
    }


def build_sparse_waypoints(
    full_wgs, cumulative, checkpoint_dist, checkpoints_wgs, schedule, total_distance, speed
):
    """沿折线按 12 m 重采样 + 保留急转弯顶点，时间戳按累计距离分配。"""
    total = cumulative[-1]
    distances = set()
    distance = 0.0
    while distance < total:
        distances.add(round(distance, 3))
        distance += 12.0
    distances.add(round(total, 3))
    distances.update(round(value, 3) for value in cumulative if value > checkpoint_dist["P4"] and value < checkpoint_dist["P4"] + 100.0)
    for key in checkpoint_dist:
        distances.add(round(checkpoint_dist[key], 3))

    # 急转弯折线顶点（相邻方向夹角 > 25°）也加入，避免样条切角。
    for index in range(1, len(full_wgs) - 1):
        a, b, c = full_wgs[index - 1], full_wgs[index], full_wgs[index + 1]
        bearing1 = math.atan2(
            (b[1] - a[1]) * math.cos(math.radians(a[0])), b[0] - a[0]
        )
        bearing2 = math.atan2(
            (c[1] - b[1]) * math.cos(math.radians(b[0])), c[0] - b[0]
        )
        delta = abs((bearing2 - bearing1 + math.pi) % (2.0 * math.pi) - math.pi)
        if delta > math.radians(25.0):
            distances.add(round(cumulative[index], 3))

    ordered = sorted(distances)
    waypoints = []
    checkpoint_by_distance = {
        round(value, 3): key for key, value in checkpoint_dist.items() if key != "P1"
    }
    checkpoint_by_distance[round(0.0, 3)] = "P1"
    checkpoint_distances = sorted(set(round(value, 3) for value in checkpoint_dist.values()))

    def near_checkpoint(distance):
        return any(abs(distance - item) < 12.0 for item in checkpoint_distances)

    last_point = None
    for distance in ordered:
        lat, lng = interpolate_at_distance(full_wgs, cumulative, distance)
        key = checkpoint_by_distance.get(round(distance, 3))
        if key:
            # 打卡点使用原始 GCJ-02 坐标，保证与客户端打卡记录绝对一致。
            gcj = CHECKPOINTS_GCJ[key]
            point = (gcj["lat"], gcj["lng"])
        else:
            # 打卡点前后 12 m（沿路距离）不插入普通采样点：打卡点原始坐标与
            # OSRM 吸附点存在 2~5 m 偏差，二者相邻会造成空间速度尖峰。
            if near_checkpoint(distance):
                continue
            point = wgs84_to_gcj02(lat, lng)
        if (
            key is None
            and last_point is not None
            and distance < total - 1e-6
            and haversine_m(last_point, point) < 3.0
        ):
            continue
        timestamp = START_TS_MS + int(round(distance / speed * 1000.0))
        waypoints.append(
            {
                "latitude": round(point[0], 6),
                "longitude": round(point[1], 6),
                "timestamp": timestamp,
                "distance_m": round(distance, 1),
            }
        )
        last_point = point

    # 清理末尾与终点空间距离 <3 m 的普通点，避免出现 <1 s 的超短末段
    # （首尾时间戳强制对齐 0 s / 750 s 后，末段间隔应保持 1 Hz 量级）。
    while len(waypoints) >= 2:
        previous = waypoints[-2]
        last = waypoints[-1]
        if previous["timestamp"] == START_TS_MS:
            break
        if haversine_m(
            (previous["latitude"], previous["longitude"]),
            (last["latitude"], last["longitude"]),
        ) >= 3.0:
            break
        waypoints.pop(-2)

    # 首尾时间戳绝对对齐起点/总时长（避免浮点累计误差导致 749.7s 之类的偏差）。
    if waypoints:
        waypoints[0]["timestamp"] = START_TS_MS
        waypoints[-1]["timestamp"] = START_TS_MS + int(round(TARGET_DURATION_S * 1000))

    # 保证严格递增（理论上间隔远大于 1 ms，这里只做最后保险）。
    for index in range(1, len(waypoints)):
        if waypoints[index]["timestamp"] <= waypoints[index - 1]["timestamp"]:
            waypoints[index]["timestamp"] = waypoints[index - 1]["timestamp"] + 1000
    return waypoints


def fetch_sports(bounds, refresh=False):
    lat_min, lng_min, lat_max, lng_max = bounds
    bbox = f"{lat_min:.6f},{lng_min:.6f},{lat_max:.6f},{lng_max:.6f}"
    query = f"""
[out:json][timeout:120];
(
  way["leisure"~"track|pitch|stadium|sports_centre"]({bbox});
  way["sport"]({bbox});
);
out tags geom;
"""
    try:
        payload = overpass(query, refresh=refresh)
    except RuntimeError as exc:
        print(f"  [warn] 体育设施查询失败（不影响主路线）：{exc}")
        return []
    facilities = []
    for element in payload.get("elements", []):
        tags = element.get("tags", {})
        geometry = [(node["lat"], node["lon"]) for node in element.get("geometry", [])]
        if not geometry:
            continue
        facilities.append(
            {
                "id": element.get("id"),
                "tags": {key: tags.get(key) for key in ("name", "leisure", "sport")},
                "geometry": [[round(lat, 7), round(lng, 7)] for lat, lng in geometry],
                "perimeter_m": round(polyline_length(geometry + [geometry[0]]), 1),
            }
        )
    return facilities


def write_outputs(route):
    # route_plan.json
    with open(os.path.join(OUT_DIR, "route_plan.json"), "w", encoding="utf-8") as handle:
        json.dump(route, handle, ensure_ascii=False, indent=2)

    # route_plan.geojson（WGS84 展示；打卡点附 GCJ-02 属性）
    features = [
        {
            "type": "Feature",
            "properties": {"kind": "route", "name": "SHNU 跑步路线（WGS84）", "distance_m": route["total_distance_m"]},
            "geometry": {"type": "LineString", "coordinates": [[lng, lat] for lat, lng in route["full_polyline_wgs84"]]},
        }
    ]
    for key, item in route["checkpoints"].items():
        features.append(
            {
                "type": "Feature",
                "properties": {
                    "kind": "checkpoint",
                    "id": key,
                    "name": item["name"],
                    "gcj02_lat": item["gcj02"]["lat"],
                    "gcj02_lng": item["gcj02"]["lng"],
                    "timestamp": route["checkpoint_schedule"][key]["timestamp"],
                },
                "geometry": {"type": "Point", "coordinates": [item["wgs84"]["lng"], item["wgs84"]["lat"]]},
            }
        )
    for index, item in enumerate(route["sparse_waypoints"]):
        # sparse_waypoints 为 GCJ-02，展示到 OSM（WGS84）地图前需转换。
        sparse_lat, sparse_lng = gcj02_to_wgs84(item["latitude"], item["longitude"])
        features.append(
            {
                "type": "Feature",
                "properties": {"kind": "sparse_waypoint", "index": index},
                "geometry": {"type": "Point", "coordinates": [round(sparse_lng, 7), round(sparse_lat, 7)]},
            }
        )
    for facility in route["sports_facilities"]:
        features.append(
            {
                "type": "Feature",
                "properties": {"kind": "sports", "id": facility["id"], **facility["tags"]},
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[[lng, lat] for lat, lng in facility["geometry"]]],
                },
            }
        )
    geojson = {"type": "FeatureCollection", "features": features}
    with open(os.path.join(OUT_DIR, "route_plan.geojson"), "w", encoding="utf-8") as handle:
        json.dump(geojson, handle, ensure_ascii=False, indent=2)

    # route_preview.html
    preview = build_preview_html(route, geojson)
    with open(os.path.join(OUT_DIR, "route_preview.html"), "w", encoding="utf-8") as handle:
        handle.write(preview)

    # validation_report.md / README.md
    with open(os.path.join(OUT_DIR, "validation_report.md"), "w", encoding="utf-8") as handle:
        handle.write(build_validation_report(route))
    with open(os.path.join(OUT_DIR, "README.md"), "w", encoding="utf-8") as handle:
        handle.write(build_readme(route))


def build_preview_html(route, geojson):
    data = json.dumps(geojson, ensure_ascii=False)
    schedule_rows = "".join(
        f"<tr><td>{item['name']}</td><td>{item['distance_m']} m</td>"
        f"<td>{item['elapsed_s']} s</td><td>{item['timestamp']}</td></tr>"
        for item in route["checkpoint_schedule"].values()
    )
    return """<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>SHNU 跑步路线预览（OSM / WGS84）</title>
<link rel="stylesheet" href="https://unpkg.com/leaflet@1.9.4/dist/leaflet.css" />
<script src="https://unpkg.com/leaflet@1.9.4/dist/leaflet.js"></script>
<style>
  html, body { margin: 0; height: 100%; font-family: system-ui, "Microsoft YaHei", sans-serif; }
  #map { height: 72vh; }
  #panel { padding: 10px 16px; font-size: 13px; }
  table { border-collapse: collapse; }
  td, th { border: 1px solid #ccc; padding: 3px 8px; }
  .hint { color: #666; }
</style>
</head>
<body>
<div id="map"></div>
<div id="panel">
  <b>SHNU 跑步路线规划预览</b>（底图 OSM，坐标 WGS84；路线总长 __DIST__ m，计划 __DUR__ s）
  <div class="hint">绿色=路线；红色=4 个打卡点（按 P1→P2→P3→P4 打卡）；蓝色=sparse waypoints；灰色=OSM 体育场地块。
  需联网加载 OSM 瓦片与 Leaflet CDN。</div>
  <table>
    <tr><th>打卡点</th><th>累计距离</th><th>打卡时刻</th><th>Unix 毫秒时间戳</th></tr>
    __ROWS__
  </table>
</div>
<script>
const geojson = __GEOJSON__;
const map = L.map('map');
let tileErrorShown = false;
const tileLayer = L.tileLayer('https://tile.openstreetmap.org/{z}/{x}/{y}.png', {
  maxZoom: 19, attribution: '&copy; OpenStreetMap contributors'
});
tileLayer.on('tileerror', () => {
  if (!tileErrorShown) {
    tileErrorShown = true;
    const hint = document.createElement('p');
    hint.style.color = '#b2182b';
    hint.textContent = '地图瓦片加载失败：请检查网络。路线几何数据已内嵌在页面中，坐标仍可查看。';
    document.getElementById('panel').prepend(hint);
  }
});
tileLayer.addTo(map);

const routeLayer = L.geoJSON(geojson, {
  filter: f => f.properties.kind === 'route',
  style: () => ({ color: '#1a9850', weight: 5, opacity: 0.9 })
}).addTo(map);

L.geoJSON(geojson, {
  filter: f => f.properties.kind === 'sports',
  style: () => ({ color: '#888', weight: 1, fillColor: '#bbb', fillOpacity: 0.25 })
}).addTo(map);

L.geoJSON(geojson, {
  filter: f => f.properties.kind === 'sparse_waypoint',
  pointToLayer: (f, latlng) => L.circleMarker(latlng, { radius: 2.5, color: '#1f78b4', weight: 1 })
}).addTo(map);

L.geoJSON(geojson, {
  filter: f => f.properties.kind === 'checkpoint',
  pointToLayer: (f, latlng) => L.circleMarker(latlng, {
    radius: 7, color: '#b2182b', weight: 2, fillColor: '#ef8a62', fillOpacity: 0.9
  }),
  onEachFeature: (f, layer) => layer.bindPopup(
    `<b>${f.properties.id} ${f.properties.name}</b><br>` +
    `GCJ-02: ${f.properties.gcj02_lat.toFixed(6)}, ${f.properties.gcj02_lng.toFixed(6)}` +
    `<br>timestamp: ${f.properties.timestamp}`
  )
}).addTo(map);

map.fitBounds(routeLayer.getBounds(), { padding: [30, 30] });
</script>
</body>
</html>
""".replace("__DIST__", str(route["total_distance_m"])).replace(
        "__DUR__", str(route["total_duration_s"])
    ).replace("__ROWS__", schedule_rows).replace("__GEOJSON__", data)


def build_validation_report(route):
    track = route["stadium_track"]
    v = route["validation"]
    rows = "\n".join(
        f"| {key} | {item['distance_m']} | {item['elapsed_s']} |"
        for key, item in route["checkpoint_schedule"].items()
    )
    changes = "\n".join(
        f"| {i+1} | {e['start_progress_m']:.1f}–{e['end_progress_m']:.1f} | "
        f"{e['from_radius_m']:.2f} → {e['target_radius_m']:.2f} | {e['lateral_shift_m']:+.2f} |"
        for i, e in enumerate(track['lane_changes'])
    )
    return f"""# 操场胶囊跑圈模拟路线校验

数据为明确标识的本地合成场景，未使用账号，未调用学校接口。地图 API 不集成进客户端。

## 路线
P1 → P2 → P3 → P4 后，从操场东侧接入红色跑道，绕胶囊形跑道补足里程，终点在跑道上。
总长度 {route['total_distance_m']} m，总时长 {route['total_duration_s']} s。
接驳 {track['access_length_m']:.1f} m；跑道部分 {track['running_length_m']:.1f} m；
完整 {track['completed_laps']} 圈 + {track['partial_lap_fraction']:.3f} 圈，参考周长 {track['reference_lap_length_m']:.2f} m。

| 打卡点 | 累计距离(m) | 时间(s) |
|---|---|---|
{rows}

## 跑道依据与连续变道
用户标注结合 Esri 卫星影像确认操场。OSM way 548938306 的运动场多边形包含凸出的设施，
不能把其外边界当作跑道。采用两条直道 + 两个半圆，拟合弯道圆心并保持切线连续。
参考半径 {track['reference_radius_m']} m，直道长度 {track['straight_length_m']} m。
道位沿直道在约 32–42 m 范围内以五次平滑函数横移，横向速度和加速度在变道两端为零。
模拟道位半径限制为 {track['track_band_radius_m']} m；圈间道位有差异，弯道不突然横切。
车道与圆心是影像近似模型，并非官方测绘，模拟编号不等同于实际跑道编号。

| 变道 | 参考进度(m) | 道位半径(m) | 横移(m) |
|---|---|---|---|
{changes}

## 障碍校验与局限
OSM 建筑/水域面 {v['obstacle_polygons']}，围墙/水线 {v['obstacle_lines']}，
桥梁 {v['bridge_ways']}；规划折线硬穿越 {v['crossing_count']}，真实桥面跨水豁免 {v['waived_crossing_count']}。
P3→P4 跨水段为 bridge=yes 标注的桥梁。
接驳按用户白色画笔路线配准：环岛南侧沿路行进，经东侧入口向南绕过设施，再向北并入跑道。
该段不是从入口斜切到跑道中部；影像配准存在误差，入口开放与门禁需实地确认。
公开地图缺失的围栏、临时障碍和影像时间变化无法由此校验排除。
各圈近距重复是跑圈的正常结果，只在跑道宽度内变化道位，不以避开检测为目标。

## 坐标与复现
输入打卡点按 GCJ-02 处理，地图几何为 WGS84；转换使用迭代反解。
python docs/route_plan/plan_route.py
cargo run --manifest-path src-tauri/Cargo.toml --release --offline --example synthesize_planned_route
python docs/route_plan/validate_dense_track.py
python tools/plot_track.py docs/route_plan/dense_track_sample.json --marks tools/checkpoints.json
"""


def build_readme(route):
    t=route['stadium_track']
    return f"""# 操场胶囊跑圈模拟方案

打完 P1→P4 后进入用户圈出的操场，在红色跑道上跑胶囊形路线，直道逐步变道，各圈道位有差异。
总里程 {route['total_distance_m']} m / {route['total_duration_s']} s；
接驳 {t['access_length_m']:.1f} m，跑道内 {t['completed_laps']} 圈 + {t['partial_lap_fraction']:.3f} 圈。
终点在跑道上，不返回 P4。仅本地合成场景，未使用真实账号、未提交任何数据。

- plan_route.py：打卡路由 + 操场组合规划，带公开地图 API 缓存。
- stadium_track.py：胶囊几何、跑道近似带、渐进变道。
- route_plan.json / route_plan.geojson：双坐标路线、锚点、圈数、变道参数。
- route_preview.html：OSM 网页预览。
- dense_track_sample.json：Rust 合成器输出，带 synthetic 标识。
- validate_dense_track.py / dense_track_validation.md：端到端验证。
- validation_report.md：规划、道位与影像/门禁局限说明。
- track_overview_osm.png / track_stadium_esri.png：全景/卫星放大预览。

OSM 是 WGS84；打卡点与稠密轨迹是 GCJ-02。tools/checkpoints.json 的打卡点保持原值。
入口按影像推断，开放状态需实地确认；跑道车道为近似模拟几何，非官方测绘。

从项目根目录运行：
```powershell
python docs/route_plan/plan_route.py
cargo run --manifest-path src-tauri/Cargo.toml --release --offline --example synthesize_planned_route
python docs/route_plan/validate_dense_track.py
python tools/plot_track.py docs/route_plan/dense_track_sample.json --marks tools/checkpoints.json -o docs/route_plan/track_overview_osm.png
```
"""


def main():
    refresh = "--refresh" in sys.argv[1:]
    print("== SHNU 路线规划（公开地图 API；不使用真实账号）==")
    route = build_route(refresh=refresh)

    # 摘要输出
    print(f"总里程：{route['total_distance_m']} m（目标 {TARGET_DISTANCE_M} m）")
    print(f"总时长：{route['total_duration_s']} s，平均 {route['meta']['average_speed_mps']} m/s")
    for key, item in route["checkpoint_schedule"].items():
        print(f"  {key} {item['name']}: {item['distance_m']} m, {item['elapsed_s']} s")
    print(f"sparse waypoints：{len(route['sparse_waypoints'])} 个")
    print(
        "障碍物校验：多边形 {} / 线 {} / 桥面 {}，硬穿越 {} 次，桥面豁免 {} 处".format(
            route["validation"]["obstacle_polygons"],
            route["validation"]["obstacle_lines"],
            route["validation"]["bridge_ways"],
            route["validation"]["crossing_count"],
            route["validation"]["waived_crossing_count"],
        )
    )
    if route["validation"]["crossing_count"] > 0:
        print("  !! 存在穿越，需调整路线")
        for item in route["validation"]["crossings"][:5]:
            print("   ", item)

    write_outputs(route)
    print("已生成：route_plan.json / route_plan.geojson / route_preview.html / validation_report.md / README.md")
    return 0 if route["validation"]["crossing_count"] == 0 else 2


if __name__ == "__main__":
    sys.exit(main())
