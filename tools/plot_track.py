# -*- coding: utf-8 -*-
"""把轨迹点叠加到真实地图瓦片上，输出一张 PNG。

用法示例：
  python tools/plot_track.py docs/route_plan/dense_track_sample.json
  python tools/plot_track.py track.csv -o out.png --crs wgs84 --provider esri
  python tools/plot_track.py a.json --marks tools/checkpoints.json --provider amap

输入格式（自动识别）：
  .json     数组或含 nodes/points/track/polyline 的对象；元素为 {lat,lng} / {lat,lon} / [lat,lng]
            有 timestamp / speed 字段时会用于统计与配色
  .csv      含 lat,lng(或 lon/longitude/latitude) 列，可选 timestamp,speed
  .geojson  LineString / MultiLineString（坐标顺序 lng,lat）
  .gpx      trkpt（WGS84）

坐标系：--crs gcj02(默认，与本项目打卡点一致) | wgs84。脚本会自动转换成底图所用坐标系。
底图：osm(WGS84, 默认) | esri 卫星(WGS84) | amap 高德(GCJ-02)。瓦片缓存在 tools/.tile_cache。
依赖：pillow、requests。
"""
import argparse
import csv
import json
import math
import os
import sys
import time
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor

import requests
from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
CACHE = os.path.join(HERE, ".tile_cache")
UA = "shnu-runner-trackplot/1.0 (personal dev tool)"

PROVIDERS = {
    "osm": dict(url="https://tile.openstreetmap.org/{z}/{x}/{y}.png", crs="wgs84", maxz=19,
                attr="© OpenStreetMap contributors"),
    "esri": dict(url="https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{z}/{y}/{x}",
                 crs="wgs84", maxz=19, attr="Imagery © Esri"),
    "amap": dict(url="https://webrd0{s}.is.autonavi.com/appmaptile?lang=zh_cn&size=1&scale=1&style=8&x={x}&y={y}&z={z}",
                 crs="gcj02", maxz=18, attr="© 高德地图"),
}

# ---------------- GCJ-02 <-> WGS84 ----------------
_A, _EE = 6378245.0, 0.00669342162296594323


def _out_of_china(lat, lng):
    return not (73.66 < lng < 135.05 and 3.86 < lat < 53.55)


def _tl(x, y):
    r = -100 + 2 * x + 3 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * math.sqrt(abs(x))
    r += (20 * math.sin(6 * x * math.pi) + 20 * math.sin(2 * x * math.pi)) * 2 / 3
    r += (20 * math.sin(y * math.pi) + 40 * math.sin(y / 3 * math.pi)) * 2 / 3
    r += (160 * math.sin(y / 12 * math.pi) + 320 * math.sin(y * math.pi / 30)) * 2 / 3
    return r


def _tg(x, y):
    r = 300 + x + 2 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * math.sqrt(abs(x))
    r += (20 * math.sin(6 * x * math.pi) + 20 * math.sin(2 * x * math.pi)) * 2 / 3
    r += (20 * math.sin(x * math.pi) + 40 * math.sin(x / 3 * math.pi)) * 2 / 3
    r += (150 * math.sin(x / 12 * math.pi) + 300 * math.sin(x / 30 * math.pi)) * 2 / 3
    return r


def wgs_to_gcj(lat, lng):
    if _out_of_china(lat, lng):
        return lat, lng
    dl, dg = _tl(lng - 105, lat - 35), _tg(lng - 105, lat - 35)
    rad = lat / 180 * math.pi
    m = 1 - _EE * math.sin(rad) ** 2
    sq = math.sqrt(m)
    dl = dl * 180 / ((_A * (1 - _EE)) / (m * sq) * math.pi)
    dg = dg * 180 / (_A / sq * math.cos(rad) * math.pi)
    return lat + dl, lng + dg


def gcj_to_wgs(lat, lng):
    wl, wg = lat, lng
    for _ in range(5):  # 迭代求逆，精度远小于 1 m
        gl, gg = wgs_to_gcj(wl, wg)
        wl += lat - gl
        wg += lng - gg
    return wl, wg


def convert(pts, src, dst):
    """pts 元素为 tuple，前两项是 (lat, lng)，其余原样保留。"""
    if src == dst:
        return pts
    f = gcj_to_wgs if src == "gcj02" else wgs_to_gcj
    return [(*f(p[0], p[1]), *p[2:]) for p in pts]


# ---------------- 读取 ----------------
def _pt(o):
    """返回 (lat, lng, t_ms|None, speed|None)"""
    if isinstance(o, dict):
        lat = next((o[k] for k in ("lat", "latitude", "Lat") if k in o), None)
        lng = next((o[k] for k in ("lng", "lon", "longitude", "Lng", "Lon") if k in o), None)
        if lat is None or lng is None:
            return None
        t = o.get("timestamp", o.get("time", o.get("t")))
        return float(lat), float(lng), (float(t) if isinstance(t, (int, float)) else None), o.get("speed")
    if isinstance(o, (list, tuple)) and len(o) >= 2:
        return float(o[0]), float(o[1]), None, None
    return None


def load_points(path):
    ext = os.path.splitext(path)[1].lower()
    out = []
    if ext == ".csv":
        with open(path, encoding="utf-8-sig", newline="") as f:
            for r in csv.DictReader(f):
                r = {k.strip().lower(): v for k, v in r.items() if k}
                try:
                    t = r.get("timestamp") or r.get("time")
                    s = r.get("speed")
                    out.append((float(r.get("lat") or r["latitude"]),
                                float(r.get("lng") or r.get("lon") or r["longitude"]),
                                float(t) if t and t.replace(".", "", 1).isdigit() else None,
                                float(s) if s else None))
                except (KeyError, ValueError):
                    continue
    elif ext == ".gpx":
        for e in ET.parse(path).getroot().iter():
            if e.tag.endswith("trkpt"):
                out.append((float(e.get("lat")), float(e.get("lon")), None, None))
    else:
        d = json.load(open(path, encoding="utf-8"))
        if isinstance(d, dict) and d.get("type") in ("FeatureCollection", "Feature", "LineString", "MultiLineString"):
            def walk(g):
                t = g.get("type")
                if t == "FeatureCollection":
                    for x in g["features"]:
                        walk(x)
                elif t == "Feature":
                    walk(g["geometry"])
                elif t == "LineString":
                    out.extend((c[1], c[0], None, None) for c in g["coordinates"])
                elif t == "MultiLineString":
                    for ln in g["coordinates"]:
                        out.extend((c[1], c[0], None, None) for c in ln)
            walk(d)
        else:
            if isinstance(d, dict):
                d = next((d[k] for k in ("nodes", "points", "track", "polyline",
                                         "full_polyline_gcj02", "full_polyline_wgs84") if k in d), None)
                if d is None:
                    sys.exit("JSON 中找不到点数组（尝试 nodes/points/track/polyline）")
            out = [p for p in map(_pt, d) if p]
    if len(out) < 2:
        sys.exit("有效轨迹点少于 2 个: " + path)
    return out


# ---------------- 瓦片 ----------------
def ll2px(lat, lng, z):
    n = 256 * 2 ** z
    x = (lng + 180) / 360 * n
    s = math.sin(math.radians(lat))
    y = (0.5 - math.log((1 + s) / (1 - s)) / (4 * math.pi)) * n
    return x, y


def fetch_tile(name, z, x, y, sess):
    p = os.path.join(CACHE, name, str(z), str(x), f"{y}.png")
    if os.path.exists(p):
        return Image.open(p).convert("RGB")
    url = PROVIDERS[name]["url"].format(z=z, x=x, y=y, s=1 + (x + y) % 4)
    last = None
    for i in range(3):
        try:
            r = sess.get(url, timeout=15)
            r.raise_for_status()
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "wb") as fh:
                fh.write(r.content)
            return Image.open(p).convert("RGB")
        except Exception as e:  # noqa
            last = e
            time.sleep(1 + i)
    sys.exit(f"瓦片下载失败 {url}: {last}")


def build_basemap(name, bbox, width_px, zoom=None):
    lat0, lat1, lng0, lng1 = bbox  # lat0 南 lat1 北
    maxz = PROVIDERS[name]["maxz"]
    if zoom is None:
        zoom = maxz
        while zoom > 3:
            xa, _ = ll2px(lat1, lng0, zoom)
            xb, _ = ll2px(lat0, lng1, zoom)
            if xb - xa <= width_px:
                break
            zoom -= 1
    zoom = min(zoom, maxz)
    xa, ya = ll2px(lat1, lng0, zoom)
    xb, yb = ll2px(lat0, lng1, zoom)
    tx0, tx1, ty0, ty1 = int(xa // 256), int(xb // 256), int(ya // 256), int(yb // 256)
    ntiles = (tx1 - tx0 + 1) * (ty1 - ty0 + 1)
    if ntiles > 150:
        sys.exit(f"需要 {ntiles} 张瓦片，范围太大；请减小范围或降低 --width")
    print(f"底图 {name} z={zoom}，{ntiles} 张瓦片（缓存于 {CACHE}）")
    sess = requests.Session()
    sess.headers["User-Agent"] = UA
    jobs = [(x, y) for y in range(ty0, ty1 + 1) for x in range(tx0, tx1 + 1)]
    with ThreadPoolExecutor(4) as ex:
        tiles = list(ex.map(lambda t: fetch_tile(name, zoom, t[0], t[1], sess), jobs))
    img = Image.new("RGB", ((tx1 - tx0 + 1) * 256, (ty1 - ty0 + 1) * 256))
    for (x, y), t in zip(jobs, tiles):
        img.paste(t, ((x - tx0) * 256, (y - ty0) * 256))
    return img, zoom, tx0 * 256, ty0 * 256


# ---------------- 绘制 ----------------
def font(size):
    for f in ("msyh.ttc", "simhei.ttf", "NotoSansCJK-Regular.ttc", "arial.ttf"):
        try:
            return ImageFont.truetype(f, size)
        except OSError:
            pass
    return ImageFont.load_default(size)


def ramp(t):
    """0→1：蓝 → 青 → 黄 → 红"""
    st = [(0, (40, 90, 255)), (.35, (0, 200, 220)), (.7, (255, 200, 0)), (1, (235, 40, 40))]
    t = min(max(t, 0.0), 1.0)
    for (a, ca), (b, cb) in zip(st, st[1:]):
        if t <= b:
            u = (t - a) / (b - a)
            return tuple(int(ca[i] + (cb[i] - ca[i]) * u) for i in range(3))
    return st[-1][1]


def main():
    ap = argparse.ArgumentParser(description="轨迹叠加真实地图图片")
    ap.add_argument("input")
    ap.add_argument("-o", "--output", help="输出 PNG，默认 <输入名>_map.png")
    ap.add_argument("--crs", choices=["gcj02", "wgs84"], default="gcj02", help="输入坐标系（默认 gcj02）")
    ap.add_argument("--provider", choices=list(PROVIDERS), default="osm")
    ap.add_argument("--marks", help="标记点 JSON：[{name,lat,lng}]，坐标系同 --crs")
    ap.add_argument("--width", type=int, default=1800, help="地图宽度像素上限（决定缩放级别）")
    ap.add_argument("--zoom", type=int, help="强制缩放级别")
    ap.add_argument("--pad", type=float, default=0.12, help="轨迹外扩比例")
    ap.add_argument("--line", type=float, default=5, help="线宽(px)")
    ap.add_argument("--color", choices=["progress", "speed", "solid"], default="progress",
                    help="progress=按时间先后渐变；speed=按速度；solid=纯红")
    ap.add_argument("--points", action="store_true", help="同时画出每个原始采样点")
    ap.add_argument("--title", default="")
    a = ap.parse_args()

    pts = load_points(a.input)
    marks = json.load(open(a.marks, encoding="utf-8")) if a.marks else []
    prov_crs = PROVIDERS[a.provider]["crs"]
    P = convert(pts, a.crs, prov_crs)
    M = convert([(m["lat"], m["lng"], m.get("name", "")) for m in marks], a.crs, prov_crs)

    allp = [(p[0], p[1]) for p in P] + [(m[0], m[1]) for m in M]
    lat0, lat1 = min(p[0] for p in allp), max(p[0] for p in allp)
    lng0, lng1 = min(p[1] for p in allp), max(p[1] for p in allp)
    dlat, dlng = max(lat1 - lat0, 2e-4), max(lng1 - lng0, 2e-4)
    bbox = (lat0 - dlat * a.pad, lat1 + dlat * a.pad, lng0 - dlng * a.pad, lng1 + dlng * a.pad)

    base, z, ox, oy = build_basemap(a.provider, bbox, a.width, a.zoom)
    xa, ya = ll2px(bbox[1], bbox[2], z)
    xb, yb = ll2px(bbox[0], bbox[3], z)
    cx0, cy0, cx1, cy1 = int(xa - ox), int(ya - oy), int(xb - ox), int(yb - oy)
    base = base.crop((cx0, cy0, cx1, cy1))
    if a.provider == "esri":  # 卫星图略压暗，线条更突出
        base = Image.blend(base, Image.new("RGB", base.size, (0, 0, 0)), 0.15)

    S = 2  # 超采样抗锯齿
    W, H = base.size
    ov = Image.new("RGBA", (W * S, H * S), (0, 0, 0, 0))
    d = ImageDraw.Draw(ov)

    def px(lat, lng):
        x, y = ll2px(lat, lng, z)
        return (x - ox - cx0) * S, (y - oy - cy0) * S

    xy = [px(p[0], p[1]) for p in P]
    n = len(xy)
    speeds = [p[3] for p in P if isinstance(p[3], (int, float))]
    use_speed = a.color == "speed" and len(speeds) > n * 0.5
    smin, smax = (min(speeds), max(speeds)) if speeds else (0, 1)

    def col(i):
        if a.color == "solid":
            return (230, 40, 40)
        if use_speed:
            s = P[i][3] if isinstance(P[i][3], (int, float)) else smin
            return ramp((s - smin) / (smax - smin + 1e-9))
        return ramp(i / max(n - 1, 1))

    w = int(a.line * S)
    d.line(xy, fill=(255, 255, 255, 230), width=w + 4 * S, joint="curve")  # 白色描边
    for i in range(n - 1):
        c = col(i) + (255,)
        d.line([xy[i], xy[i + 1]], fill=c, width=w)
        r = w / 2
        d.ellipse([xy[i][0] - r, xy[i][1] - r, xy[i][0] + r, xy[i][1] + r], fill=c)
    if a.points:
        r = 2.2 * S
        for p in xy:
            d.ellipse([p[0] - r, p[1] - r, p[0] + r, p[1] + r], fill=(0, 0, 0, 200))

    def dot(p, c, r):
        d.ellipse([p[0] - r * S, p[1] - r * S, p[0] + r * S, p[1] + r * S],
                  fill=c, outline=(255, 255, 255, 255), width=3 * S)

    f = font(15 * S)
    for i, m in enumerate(M):  # 标记点
        p = px(m[0], m[1])
        dot(p, (255, 140, 0, 255), 8)
        label = m[2] or str(i + 1)
        tb = d.textbbox((0, 0), label, font=f)
        tx, ty = p[0] + 12 * S, p[1] - (tb[3] - tb[1]) / 2 - 2 * S
        d.rounded_rectangle([tx - 4 * S, ty - 2 * S, tx + tb[2] + 4 * S, ty + tb[3] + 4 * S], 4 * S,
                            fill=(255, 255, 255, 220))
        d.text((tx, ty), label, font=f, fill=(30, 30, 30, 255))
    dot(xy[0], (30, 170, 70, 255), 9)
    dot(xy[-1], (220, 40, 40, 255), 9)

    out = Image.alpha_composite(base.convert("RGBA").resize((W * S, H * S), Image.LANCZOS), ov)
    out = out.resize((W, H), Image.LANCZOS).convert("RGB")

    # 信息栏 + 版权
    dr = ImageDraw.Draw(out)
    dist = 0.0
    for p, q in zip(P, P[1:]):
        la = math.radians((p[0] + q[0]) / 2)
        dist += math.hypot((q[0] - p[0]) * 111320, (q[1] - p[1]) * 111320 * math.cos(la))
    info = [a.title or os.path.basename(a.input), f"{n} 点  约 {dist:.0f} m"]
    ts = [p[2] for p in P if p[2]]
    if len(ts) > 1:
        info[1] += f"  {(ts[-1] - ts[0]) / 1000:.0f} s"
    info[1] += "  绿=起点 红=终点"
    fi = font(16)
    box_w = max(dr.textlength(s, font=fi) for s in info) + 20
    dr.rounded_rectangle([10, 10, 10 + box_w, 10 + 24 * len(info) + 10], 6, fill=(255, 255, 255))
    for i, s in enumerate(info):
        dr.text((20, 15 + 24 * i), s, font=fi, fill=(30, 30, 30))
    fa = font(12)
    at = PROVIDERS[a.provider]["attr"]
    tw = dr.textlength(at, font=fa)
    dr.rectangle([W - tw - 12, H - 20, W, H], fill=(255, 255, 255))
    dr.text((W - tw - 6, H - 18), at, font=fa, fill=(60, 60, 60))

    outp = a.output or os.path.splitext(a.input)[0] + "_map.png"
    out.save(outp)
    print(f"已生成 {outp}  ({W}x{H}, 约 {dist:.0f} m)")


if __name__ == "__main__":
    main()
