#[cfg(target_os = "macos")]
pub mod macos_proxy;
pub mod memory_scanner;
pub mod services;

use chrono::Local;
use memory_scanner::{check_wechat_mini_program, fetch_wechat_user_id, WechatWindowStatus};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, State};

const BASE_URL: &str = "https://cpapp.1lesson.cn/api/route";
const URL_START_RUNNING: &str = "https://cpapp.1lesson.cn/api/route/insertStartRunning";
const URL_SELECT_ROUTE: &str = "https://cpapp.1lesson.cn/api/route/selectRoute";
const URL_SELECT_RANDOM_ROUTE: &str = "https://cpapp.1lesson.cn/api/route/selectRandomRoute";
const URL_SAVE_RUNNING_DATA: &str = "https://cpapp.1lesson.cn/api/route/saveRunningData";
const URL_SIGN_IN: &str = "https://cpapp.1lesson.cn/api/route/selectStudentSignIn";
const URL_FINISH_RUNNING: &str = "https://cpapp.1lesson.cn/api/route/insertFinishRunning";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountItem {
    pub name: String,
    pub userid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunConfig {
    pub minutes: u32,
    pub seconds: u32,
    pub distance_km: f64,
    pub count: u32,
    pub quick_mode: bool,
    pub last_selected_account: String,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            minutes: 12,
            seconds: 30,
            distance_km: 2.0,
            count: 1,
            quick_mode: false,
            last_selected_account: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedAppState {
    pub accounts: Vec<AccountItem>,
    pub config: RunConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogRecord {
    pub timestamp: String,
    pub level: String,
    pub message: String,
}

pub struct RuntimeState {
    pub logs: Mutex<Vec<LogRecord>>,
    pub http: Client,
    #[cfg(target_os = "macos")]
    pub macos_capture: std::sync::Arc<macos_proxy::MacosCaptureManager>,
}

impl RuntimeState {
    pub fn new() -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            logs: Mutex::new(Vec::new()),
            http,
            #[cfg(target_os = "macos")]
            macos_capture: std::sync::Arc::new(macos_proxy::MacosCaptureManager::new()),
        }
    }
}

fn state_file_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("无法获取应用配置目录: {}", e))?;
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    }
    Ok(dir.join("app_state.json"))
}

#[tauri::command]
fn load_app_state(app: AppHandle) -> Result<PersistedAppState, String> {
    let path = state_file_path(&app)?;
    if !path.exists() {
        return Ok(PersistedAppState::default());
    }
    let content = fs::read_to_string(&path).map_err(|e| format!("读取配置文件失败: {}", e))?;
    let parsed: PersistedAppState =
        serde_json::from_str(&content).unwrap_or_else(|_| PersistedAppState::default());
    Ok(parsed)
}

#[tauri::command]
fn save_app_state(app: AppHandle, state: PersistedAppState) -> Result<(), String> {
    let path = state_file_path(&app)?;
    let json =
        serde_json::to_string_pretty(&state).map_err(|e| format!("序列化配置失败: {}", e))?;
    fs::write(&path, json).map_err(|e| format!("写入配置文件失败: {}", e))?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct NetworkCheckResult {
    pub online: bool,
    pub latency_ms: u64,
}

#[tauri::command]
async fn check_network(runtime: State<'_, RuntimeState>) -> Result<NetworkCheckResult, String> {
    let start = Instant::now();
    let res = runtime
        .http
        .get(BASE_URL)
        .timeout(Duration::from_secs(5))
        .send()
        .await;

    let latency_ms = start.elapsed().as_millis() as u64;
    match res {
        Ok(_) => Ok(NetworkCheckResult {
            online: true,
            latency_ms,
        }),
        Err(_) => Ok(NetworkCheckResult {
            online: false,
            latency_ms,
        }),
    }
}

#[tauri::command]
fn check_wechat_window() -> WechatWindowStatus {
    check_wechat_mini_program()
}

#[tauri::command]
async fn scan_wechat_user_id() -> Result<String, String> {
    tokio::task::spawn_blocking(fetch_wechat_user_id)
        .await
        .map_err(|e| format!("扫描线程执行异常: {}", e))?
}

#[derive(Debug, Clone, Serialize)]
pub struct MacosCaptureStatusDto {
    pub cert_installed: bool,
    pub capturing: bool,
    pub message: String,
}

#[cfg(target_os = "macos")]
fn cert_dir_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("无法获取应用配置目录: {}", e))?
        .join("certs");
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("创建证书目录失败: {}", e))?;
    }
    Ok(dir)
}

#[tauri::command]
fn check_macos_capture_status(
    app: AppHandle,
    runtime: State<'_, RuntimeState>,
) -> MacosCaptureStatusDto {
    #[cfg(target_os = "macos")]
    {
        match cert_dir_path(&app) {
            Ok(dir) => {
                let s = macos_proxy::check_capture_status(&dir, &runtime.macos_capture);
                MacosCaptureStatusDto {
                    cert_installed: s.cert_installed,
                    capturing: s.capturing,
                    message: s.message,
                }
            }
            Err(err) => MacosCaptureStatusDto {
                cert_installed: false,
                capturing: false,
                message: err,
            },
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, runtime);
        MacosCaptureStatusDto {
            cert_installed: false,
            capturing: false,
            message: "仅 macOS 使用本地代理监听".to_string(),
        }
    }
}

#[tauri::command]
async fn install_macos_capture_cert(app: AppHandle) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let dir = cert_dir_path(&app)?;
        tokio::task::spawn_blocking(move || macos_proxy::install_ca_cert(&dir))
            .await
            .map_err(|e| format!("安装证书线程异常: {}", e))?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("仅 macOS 需要安装本地监听证书".to_string())
    }
}

#[tauri::command]
async fn start_macos_wechat_capture(
    app: AppHandle,
    runtime: State<'_, RuntimeState>,
) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let dir = cert_dir_path(&app)?;
        let manager = runtime.macos_capture.clone();
        macos_proxy::start_capture_user_id(dir, manager).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, runtime);
        Err("仅 macOS 支持本地监听获取".to_string())
    }
}

#[tauri::command]
fn cancel_macos_wechat_capture(runtime: State<'_, RuntimeState>) {
    #[cfg(target_os = "macos")]
    {
        runtime.macos_capture.cancel();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = runtime;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteCheckpoint {
    pub name: String,
    pub lat: f64,
    pub lng: f64,
}

#[derive(Debug, Serialize)]
pub struct StartRunResult {
    pub success: bool,
    pub record_id: String,
    pub retried_random_route: bool,
    pub error_message: String,
    pub checkpoints: Vec<RouteCheckpoint>,
}

async fn is_api_response_success(resp: reqwest::Response) -> bool {
    if !resp.status().is_success() {
        return false;
    }
    let Ok(body_text) = resp.text().await else {
        return false;
    };
    let Ok(json_val) = serde_json::from_str::<Value>(&body_text) else {
        return false;
    };
    json_val.get("status").and_then(|v| v.as_str()) == Some("success")
}

fn parse_json_coord(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

async fn fetch_user_route_checkpoints(http: &Client, user_id: &str) -> Vec<RouteCheckpoint> {
    let Ok(resp) = http
        .post(URL_SELECT_ROUTE)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(format!("userId={}", url_encode(user_id)))
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body_text) = resp.text().await else {
        return Vec::new();
    };
    let Ok(json_val) = serde_json::from_str::<Value>(&body_text) else {
        return Vec::new();
    };
    if json_val.get("status").and_then(|v| v.as_str()) != Some("success") {
        return Vec::new();
    }
    let Some(items) = json_val.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    let mut checkpoints = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let Some(lat) = parse_json_coord(item.get("latitude")) else {
            continue;
        };
        let Some(lng) = parse_json_coord(item.get("longitude")) else {
            continue;
        };
        let name = item
            .get("pathName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("打卡点 {}", idx + 1));
        checkpoints.push(RouteCheckpoint { name, lat, lng });
    }
    if checkpoints.len() == 4 {
        checkpoints
    } else {
        Vec::new()
    }
}

/// 对齐小程序 `pages_run_index.js` 的 `stopRun` 整数分钟计算逻辑：
/// `timeLeft = 1500 - elapsedSec`，`m = Math.floor(timeLeft / 60)`，`totalTime = 25 - m`。
pub fn compute_finish_total_time_minutes(elapsed_sec: u32) -> i64 {
    let time_left_sec = (1500_i64 - elapsed_sec as i64).max(0);
    let remaining_whole_minutes = time_left_sec / 60;
    (25 - remaining_whole_minutes).clamp(1, 25)
}

#[tauri::command]
async fn api_start_running_with_retry(
    user_id: String,
    runtime: State<'_, RuntimeState>,
) -> Result<StartRunResult, String> {
    let mut retries = 0usize;
    let max_retries = 2usize;
    let mut retried_random_route = false;

    while retries <= max_retries {
        let resp = runtime
            .http
            .post(URL_START_RUNNING)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(format!("userId={}", url_encode(&user_id)))
            .send()
            .await
            .map_err(|e| format!("请求新建跑步接口失败: {}", e))?;

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            return Ok(StartRunResult {
                success: false,
                record_id: String::new(),
                retried_random_route,
                error_message: format!("新建跑步请求失败 (HTTP {})", status.as_u16()),
                checkpoints: Vec::new(),
            });
        }

        let json_val: Value = serde_json::from_str(&body_text)
            .map_err(|e| format!("解析服务端响应失败: {}", e))?;

        let is_fail = json_val.get("status").and_then(|v| v.as_str()) == Some("fail");
        let err_code = json_val
            .get("data")
            .and_then(|d| d.get("errCode"))
            .and_then(|c| c.as_i64());

        if is_fail && err_code == Some(10002) {
            if retries < max_retries {
                retries += 1;
                retried_random_route = true;
                let route_body = format!(
                    "userId={}&posLongitude=121.51818147705432&posLatitude=30.837721567871231",
                    url_encode(&user_id)
                );
                let route_resp = runtime
                    .http
                    .post(URL_SELECT_RANDOM_ROUTE)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(route_body)
                    .send()
                    .await
                    .map_err(|e| format!("自动分配随机路线请求失败: {}", e))?;

                if !route_resp.status().is_success() {
                    return Ok(StartRunResult {
                        success: false,
                        record_id: String::new(),
                        retried_random_route,
                        error_message: "自动选择随机路线失败，请检查网络连接".to_string(),
                        checkpoints: Vec::new(),
                    });
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            } else {
                return Ok(StartRunResult {
                    success: false,
                    record_id: String::new(),
                    retried_random_route,
                    error_message: "请在手机/电脑「体锻打卡」小程序内手动点一次开始跑步并直接结束一次后再试".to_string(),
                    checkpoints: Vec::new(),
                });
            }
        }

        if !is_fail {
            if let Some(rec) = json_val.get("data").and_then(|d| d.get("runningRecord")) {
                let record_id = match rec {
                    Value::String(s) => s.clone(),
                    other => other.to_string().trim_matches('"').to_string(),
                };
                if !record_id.is_empty() && record_id != "null" {
                    let checkpoints = fetch_user_route_checkpoints(&runtime.http, &user_id).await;
                    return Ok(StartRunResult {
                        success: true,
                        record_id,
                        retried_random_route,
                        error_message: String::new(),
                        checkpoints,
                    });
                }
            }
        }

        let err_msg = json_val
            .get("data")
            .and_then(|d| d.get("errMsg"))
            .and_then(|m| m.as_str())
            .unwrap_or("服务端返回未知异常状态");

        return Ok(StartRunResult {
            success: false,
            record_id: String::new(),
            retried_random_route,
            error_message: err_msg.to_string(),
            checkpoints: Vec::new(),
        });
    }

    Ok(StartRunResult {
        success: false,
        record_id: String::new(),
        retried_random_route,
        error_message: "新建跑步超出重试上限".to_string(),
        checkpoints: Vec::new(),
    })
}

#[tauri::command]
async fn api_save_running_data(
    user_id: String,
    record_id: String,
    mileage: f64,
    total_time: String,
    time_left: i64,
    nowtime: i64,
    nowtimer: i64,
    runtime: State<'_, RuntimeState>,
) -> Result<bool, String> {
    let rounded_mileage = (mileage * 100.0).round() / 100.0;
    let payload = serde_json::json!({
        "userId": user_id,
        "runningRecordId": record_id,
        "mileage": rounded_mileage,
        "speedAllocation": 0,
        "totalTime": total_time,
        "timeLeft": time_left,
        "nowtime": nowtime,
        "nowtimer": nowtimer,
    });

    let resp = runtime
        .http
        .post(URL_SAVE_RUNNING_DATA)
        .json(&payload)
        .header("Content-Type", "application/json;charset=UTF-8")
        .send()
        .await
        .map_err(|e| format!("心跳上报请求失败: {}", e))?;

    Ok(is_api_response_success(resp).await)
}

#[tauri::command]
async fn api_sign_in_checkpoint(
    user_id: String,
    record_id: String,
    lng: f64,
    lat: f64,
    runtime: State<'_, RuntimeState>,
) -> Result<bool, String> {
    let form_body = format!(
        "userId={}&recordId={}&posLongitude={}&posLatitude={}",
        url_encode(&user_id),
        url_encode(&record_id),
        lng,
        lat
    );

    let resp = runtime
        .http
        .post(URL_SIGN_IN)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("打卡点请求失败: {}", e))?;

    Ok(is_api_response_success(resp).await)
}

#[tauri::command]
async fn api_finish_running(
    user_id: String,
    record_id: String,
    mileage: f64,
    elapsed_sec: u32,
    runtime: State<'_, RuntimeState>,
) -> Result<bool, String> {
    let total_time_min = compute_finish_total_time_minutes(elapsed_sec);
    let rounded_mileage = (mileage * 100.0).round() / 100.0;
    let seed_hint = record_id
        .bytes()
        .fold(0_u64, |acc, b| acc.wrapping_mul(131).wrapping_add(b as u64))
        ^ (Local::now().timestamp_millis() as u64);
    let track_points = services::simulation_route::synthesize_submission_track(
        elapsed_sec.max(60),
        rounded_mileage,
        seed_hint,
    )?;

    let payload = serde_json::json!({
        "userId": user_id,
        "runningRecordId": record_id,
        "mileage": rounded_mileage,
        "speedAllocation": 0,
        "totalTime": total_time_min,
        "data": track_points,
    });

    let resp = runtime
        .http
        .post(URL_FINISH_RUNNING)
        .json(&payload)
        .header("Content-Type", "application/json;charset=UTF-8")
        .send()
        .await
        .map_err(|e| format!("结算跑步请求失败: {}", e))?;

    Ok(is_api_response_success(resp).await)
}

#[tauri::command]
fn append_log(
    timestamp: String,
    level: String,
    message: String,
    runtime: State<'_, RuntimeState>,
) -> Result<(), String> {
    if let Ok(mut guard) = runtime.logs.lock() {
        guard.push(LogRecord {
            timestamp,
            level,
            message,
        });
    }
    Ok(())
}

#[tauri::command]
fn clear_logs(runtime: State<'_, RuntimeState>) -> Result<(), String> {
    if let Ok(mut guard) = runtime.logs.lock() {
        guard.clear();
    }
    Ok(())
}

#[tauri::command]
fn export_logs_to_file(
    app: AppHandle,
    runtime: State<'_, RuntimeState>,
) -> Result<String, String> {
    let dir = app
        .path()
        .document_dir()
        .or_else(|_| app.path().download_dir())
        .or_else(|_| app.path().app_log_dir())
        .map_err(|e| format!("无法解析日志导出目录: {}", e))?;

    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("创建日志导出目录失败: {}", e))?;
    }

    let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let file_path = dir.join(format!("shnurunning_logs_{}.txt", ts));

    let line_ending = if cfg!(target_os = "windows") { "\r\n" } else { "\n" };
    let content = if let Ok(guard) = runtime.logs.lock() {
        guard
            .iter()
            .map(|item| format!("[{}] [{}] {}", item.timestamp, item.level, item.message))
            .collect::<Vec<_>>()
            .join(line_ending)
    } else {
        String::new()
    };

    fs::write(&file_path, content).map_err(|e| format!("写入日志文件失败: {}", e))?;
    Ok(file_path.to_string_lossy().to_string())
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[tauri::command]
fn get_simulation_track() -> Result<services::simulation_route::SimulationTrack, String> {
    services::simulation_route::load_simulation_track()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(RuntimeState::new())
        .on_window_event(|window, event| {
            #[cfg(target_os = "macos")]
            if matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(state) = window.try_state::<RuntimeState>() {
                    state.macos_capture.cancel();
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            load_app_state,
            save_app_state,
            check_network,
            check_wechat_window,
            scan_wechat_user_id,
            check_macos_capture_status,
            install_macos_capture_cert,
            start_macos_wechat_capture,
            cancel_macos_wechat_capture,
            api_start_running_with_retry,
            api_save_running_data,
            api_sign_in_checkpoint,
            api_finish_running,
            append_log,
            clear_logs,
            export_logs_to_file,
            get_simulation_track,
        ])
        .run(tauri::generate_context!())
        .expect("error while running SHNU Runner Tauri application");
}

#[cfg(test)]
mod tests {
    use super::compute_finish_total_time_minutes;

    #[test]
    fn finish_total_time_matches_mini_program_formula() {
        // 12m30s (750s) -> timeLeft = 750s -> floor(750/60) = 12 -> 25 - 12 = 13
        assert_eq!(compute_finish_total_time_minutes(750), 13);
        // 12m00s (720s) -> timeLeft = 780s -> floor(780/60) = 13 -> 25 - 13 = 12
        assert_eq!(compute_finish_total_time_minutes(720), 12);
        // 0s -> clamped to 1
        assert_eq!(compute_finish_total_time_minutes(0), 1);
        // >= 25m (1500s) -> 25
        assert_eq!(compute_finish_total_time_minutes(1500), 25);
        assert_eq!(compute_finish_total_time_minutes(1800), 25);
    }
}
