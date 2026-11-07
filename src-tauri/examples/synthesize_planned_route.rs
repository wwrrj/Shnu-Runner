//! 开发期工具：把 docs/route_plan/route_plan.json 里的 sparse_waypoints 喂给
//! path_synthesizer，生成 1 Hz 稠密轨迹并输出 docs/route_plan/dense_track_sample.json，
//! 供后续与真实 OSM 建筑/水域做相交校验。
//!
//! 纯本地文件处理：不联网、不读取任何账号凭证、不调用学校接口。
//! 运行方式：`cargo run --release --example synthesize_planned_route`

use std::fs;
use std::path::PathBuf;

use serde_json::json;
use serde_json::Value;
use shnu_runner_lib::services::path_synthesizer::{
    synthesize_dense_track, SparseNode, SynthesisConfig,
};

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let route_path = manifest_dir
        .join("..")
        .join("docs")
        .join("route_plan")
        .join("route_plan.json");
    let route_text = fs::read_to_string(&route_path)
        .unwrap_or_else(|error| panic!("无法读取 {:?}: {}", route_path, error));
    let route: Value = serde_json::from_str(&route_text).expect("route_plan.json 解析失败");

    let sparse = route["sparse_waypoints"]
        .as_array()
        .expect("route_plan.json 缺少 sparse_waypoints");
    let waypoints: Vec<SparseNode> = sparse
        .iter()
        .map(|item| SparseNode {
            latitude: item["latitude"].as_f64().expect("sparse_waypoints.latitude"),
            longitude: item["longitude"].as_f64().expect("sparse_waypoints.longitude"),
            timestamp: item["timestamp"].as_i64().expect("sparse_waypoints.timestamp"),
        })
        .collect();

    let dense = synthesize_dense_track(&waypoints, Some(SynthesisConfig::default()))
        .expect("轨迹合成失败");

    let first = dense.first().expect("空轨迹");
    let last = dense.last().expect("空轨迹");
    let mut deltas: Vec<i64> = dense
        .windows(2)
        .map(|pair| pair[1].timestamp - pair[0].timestamp)
        .collect();
    deltas.sort_unstable();
    let mean_interval_ms =
        deltas.iter().map(|value| *value as f64).sum::<f64>() / deltas.len() as f64;
    let min_interval_ms = *deltas.first().expect("至少一个间隔");
    let max_interval_ms = *deltas.last().expect("至少一个间隔");
    let mean_speed = dense.iter().map(|node| node.speed).sum::<f64>() / dense.len() as f64;
    let min_cadence = dense
        .iter()
        .map(|node| node.cadence)
        .fold(f64::INFINITY, f64::min);
    let max_cadence = dense
        .iter()
        .map(|node| node.cadence)
        .fold(f64::NEG_INFINITY, f64::max);
    let strictly_increasing = dense
        .windows(2)
        .all(|pair| pair[0].timestamp < pair[1].timestamp);

    let output = json!({
        "source": "docs/route_plan/route_plan.json#sparse_waypoints",
        "generator": "src-tauri/examples/synthesize_planned_route.rs",
        "coordinate_system": "GCJ-02（与客户端打卡点一致）",
        "synthetic": true,
        "intended_use": "仅本地开发测试与可视化，不代表真实运动记录",
        "note": "开发期地图校验用模拟数据；不涉及任何真实账号或学校接口。",
        "sparse_count": waypoints.len(),
        "dense_count": dense.len(),
        "strictly_increasing_timestamp": strictly_increasing,
        "mean_interval_ms": mean_interval_ms,
        "min_interval_ms": min_interval_ms,
        "max_interval_ms": max_interval_ms,
        "mean_speed_mps": mean_speed,
        "cadence_range": [min_cadence, max_cadence],
        "first": first,
        "last": last,
        "nodes": dense,
    });

    let output_path = manifest_dir
        .join("..")
        .join("docs")
        .join("route_plan")
        .join("dense_track_sample.json");
    fs::write(
        &output_path,
        serde_json::to_string_pretty(&output).expect("序列化失败"),
    )
    .expect("写入失败");

    println!("读取 sparse waypoints: {} 个", waypoints.len());
    println!(
        "生成稠密轨迹: {} 点（间隔 {:.0} ms，范围 {}~{} ms，严格递增={}）",
        dense.len(),
        mean_interval_ms,
        min_interval_ms,
        max_interval_ms,
        strictly_increasing
    );
    println!(
        "首点: ts={} ({:.6}, {:.6}) / 末点: ts={} ({:.6}, {:.6})",
        first.timestamp, first.lat, first.lng, last.timestamp, last.lat, last.lng
    );
    println!(
        "平均速度: {:.3} m/s，步频范围 [{:.1}, {:.1}] SPM",
        mean_speed, min_cadence, max_cadence
    );
    println!("输出: {:?}", output_path);
}
