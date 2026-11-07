# 操场胶囊跑圈模拟方案

打完 P1→P4 后进入用户圈出的操场，在红色跑道上跑胶囊形路线，直道逐步变道，各圈道位有差异。
总里程 2000.0 m / 750.0 s；
接驳 137.2 m，跑道内 2 圈 + 0.260 圈。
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
