//! macOS 本地一次性 HTTPS 监听抓取模块。
//!
//! 仅在用户主动触发「一键获取」时于 `127.0.0.1` 临时启动本地代理：
//! - 仅解密 `cpapp.1lesson.cn` 单个域名，提取体锻打卡 `userId`；
//! - 其他所有域名流量原封不动 TCP 透传（兼容用户已有上游代理）；
//! - 捕获成功、取消、超时或异常退出时自动恢复原系统代理配置。

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const TARGET_HOST: &str = "cpapp.1lesson.cn";
const CA_COMMON_NAME: &str = "SHNU Runner Local CA";
const CAPTURE_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Serialize)]
pub struct MacosCaptureStatus {
    pub cert_installed: bool,
    pub capturing: bool,
    pub message: String,
}

#[derive(Debug, Clone)]
struct OriginalProxy {
    service: String,
    http_enabled: bool,
    http_server: String,
    http_port: u16,
    https_enabled: bool,
    https_server: String,
    https_port: u16,
}

impl OriginalProxy {
    fn upstream_proxy(&self, local_port: u16) -> Option<(String, u16)> {
        if self.https_enabled
            && !self.https_server.is_empty()
            && self.https_port > 0
            && !(is_loopback(&self.https_server) && self.https_port == local_port)
        {
            return Some((self.https_server.clone(), self.https_port));
        }
        if self.http_enabled
            && !self.http_server.is_empty()
            && self.http_port > 0
            && !(is_loopback(&self.http_server) && self.http_port == local_port)
        {
            return Some((self.http_server.clone(), self.http_port));
        }
        None
    }

    fn restore(&self) {
        if self.http_enabled && !self.http_server.is_empty() && self.http_port > 0 {
            let _ = run_networksetup(&[
                "-setwebproxy",
                &self.service,
                &self.http_server,
                &self.http_port.to_string(),
            ]);
            let _ = run_networksetup(&["-setwebproxystate", &self.service, "on"]);
        } else {
            let _ = run_networksetup(&["-setwebproxystate", &self.service, "off"]);
        }

        if self.https_enabled && !self.https_server.is_empty() && self.https_port > 0 {
            let _ = run_networksetup(&[
                "-setsecurewebproxy",
                &self.service,
                &self.https_server,
                &self.https_port.to_string(),
            ]);
            let _ = run_networksetup(&["-setsecurewebproxystate", &self.service, "on"]);
        } else {
            let _ = run_networksetup(&["-setsecurewebproxystate", &self.service, "off"]);
        }
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

pub struct MacosCaptureManager {
    cancel_tx: Mutex<Option<watch::Sender<bool>>>,
    active_backup: Mutex<Option<OriginalProxy>>,
}

impl MacosCaptureManager {
    pub fn new() -> Self {
        Self {
            cancel_tx: Mutex::new(None),
            active_backup: Mutex::new(None),
        }
    }

    pub fn is_capturing(&self) -> bool {
        self.cancel_tx
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    pub fn cancel(&self) {
        if let Ok(mut guard) = self.cancel_tx.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(true);
            }
        }
        self.restore_backup_if_any();
    }

    pub fn restore_backup_if_any(&self) {
        if let Ok(mut guard) = self.active_backup.lock() {
            if let Some(orig) = guard.take() {
                orig.restore();
            }
        }
    }
}

impl Drop for MacosCaptureManager {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct ProxyGuard<'a> {
    manager: &'a MacosCaptureManager,
}

impl<'a> Drop for ProxyGuard<'a> {
    fn drop(&mut self) {
        self.manager.restore_backup_if_any();
        if let Ok(mut guard) = self.manager.cancel_tx.lock() {
            *guard = None;
        }
    }
}

/* ============================ 证书生成与校验 ============================ */

fn ca_paths(cert_dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    (
        cert_dir.join("ca-cert.pem"),
        cert_dir.join("ca-cert.der"),
        cert_dir.join("ca-key.pem"),
        cert_dir.join("leaf-cert.der"),
        cert_dir.join("leaf-key.der"),
    )
}

fn ensure_cert_bundle(cert_dir: &Path) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), String> {
    if !cert_dir.exists() {
        fs::create_dir_all(cert_dir).map_err(|e| format!("创建证书目录失败: {}", e))?;
    }
    let (ca_pem_path, ca_der_path, ca_key_path, leaf_der_path, leaf_key_path) = ca_paths(cert_dir);
    if ca_pem_path.exists()
        && ca_der_path.exists()
        && leaf_der_path.exists()
        && leaf_key_path.exists()
    {
        let ca_der =
            fs::read(&ca_der_path).map_err(|e| format!("读取本地 CA 证书失败: {}", e))?;
        let leaf_der =
            fs::read(&leaf_der_path).map_err(|e| format!("读取目标域名证书失败: {}", e))?;
        let leaf_key =
            fs::read(&leaf_key_path).map_err(|e| format!("读取目标域名私钥失败: {}", e))?;
        return Ok((ca_der, leaf_der, leaf_key));
    }

    let mut ca_params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, CA_COMMON_NAME);
    dn.push(DnType::OrganizationName, "SHNU Runner");
    ca_params.distinguished_name = dn;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];

    let ca_key = KeyPair::generate().map_err(|e| format!("生成 CA 密钥失败: {}", e))?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| format!("生成自签名 CA 证书失败: {}", e))?;

    let mut leaf_params = CertificateParams::new(vec![TARGET_HOST.to_string()])
        .map_err(|e| format!("构造目标域名证书参数失败: {}", e))?;
    let mut leaf_dn = DistinguishedName::new();
    leaf_dn.push(DnType::CommonName, TARGET_HOST);
    leaf_params.distinguished_name = leaf_dn;
    leaf_params.subject_alt_names = vec![SanType::DnsName(
        TARGET_HOST
            .try_into()
            .map_err(|e| format!("无效目标域名: {}", e))?,
    )];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let leaf_key = KeyPair::generate().map_err(|e| format!("生成服务端密钥失败: {}", e))?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .map_err(|e| format!("签发目标域名证书失败: {}", e))?;

    let ca_der = ca_cert.der().to_vec();
    let leaf_der = leaf_cert.der().to_vec();
    let leaf_key_der = leaf_key.serialize_der();

    fs::write(&ca_pem_path, ca_cert.pem()).map_err(|e| format!("写入 CA PEM 失败: {}", e))?;
    fs::write(&ca_der_path, &ca_der).map_err(|e| format!("写入 CA DER 失败: {}", e))?;
    fs::write(&ca_key_path, ca_key.serialize_pem())
        .map_err(|e| format!("写入 CA 私钥失败: {}", e))?;
    fs::write(&leaf_der_path, &leaf_der).map_err(|e| format!("写入域名证书失败: {}", e))?;
    fs::write(&leaf_key_path, &leaf_key_der).map_err(|e| format!("写入域名私钥失败: {}", e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&ca_key_path, fs::Permissions::from_mode(0o600));
        let _ = fs::set_permissions(&leaf_key_path, fs::Permissions::from_mode(0o600));
    }

    Ok((ca_der, leaf_der, leaf_key_der))
}

fn build_target_server_config(cert_dir: &Path) -> Result<Arc<ServerConfig>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let (ca_der, leaf_der, leaf_key_der) = ensure_cert_bundle(cert_dir)?;
    let cert_chain = vec![CertificateDer::from(leaf_der), CertificateDer::from(ca_der)];
    let private_key = PrivateKeyDer::try_from(leaf_key_der)
        .map_err(|e| format!("构造服务端私钥失败: {}", e))?;

    let mut server_cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, private_key)
        .map_err(|e| format!("初始化 TLS 服务端配置失败: {}", e))?;
    server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(server_cfg))
}

fn build_client_config() -> Arc<ClientConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut root_store = RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut cfg = ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

pub fn is_ca_trusted(cert_dir: &Path) -> bool {
    let (cert_path, _, _, _, _) = ca_paths(cert_dir);
    if !cert_path.exists() {
        return false;
    }
    let output = Command::new("security")
        .args(["verify-cert", "-c"])
        .arg(&cert_path)
        .output();
    match output {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

pub fn check_capture_status(cert_dir: &Path, manager: &MacosCaptureManager) -> MacosCaptureStatus {
    let cert_installed = is_ca_trusted(cert_dir);
    let capturing = manager.is_capturing();
    let message = if capturing {
        "正在监听「体锻打卡」请求，请在微信中打开或刷新小程序".to_string()
    } else if cert_installed {
        "本地监听证书已就绪，可以一键获取账号 ID".to_string()
    } else {
        "首次使用需安装并信任本机临时证书（仅用于解密体锻打卡域名）".to_string()
    };
    MacosCaptureStatus {
        cert_installed,
        capturing,
        message,
    }
}

pub fn install_ca_cert(cert_dir: &Path) -> Result<String, String> {
    let _ = ensure_cert_bundle(cert_dir)?;
    let (cert_path, _, _, _, _) = ca_paths(cert_dir);

    let home = std::env::var("HOME").map_err(|_| "无法获取用户主目录".to_string())?;
    let keychain = PathBuf::from(home).join("Library/Keychains/login.keychain-db");

    let output = Command::new("security")
        .args(["add-trusted-cert", "-r", "trustRoot", "-k"])
        .arg(&keychain)
        .arg(&cert_path)
        .output()
        .map_err(|e| format!("调用 macOS 钥匙串命令失败: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.contains("canceled") || stderr.contains("User canceled") {
            return Err("已取消证书信任授权".to_string());
        }
        return Err(if stderr.is_empty() {
            "安装本地证书失败，请重试并在系统弹窗中允许信任".to_string()
        } else {
            format!("安装本地证书失败: {}", stderr)
        });
    }

    if is_ca_trusted(cert_dir) {
        Ok("本地证书已安装并信任".to_string())
    } else {
        Ok("证书已写入钥匙串，如仍提示未信任请重新点击检测".to_string())
    }
}

/* ============================ 系统代理管理 ============================ */

fn run_networksetup(args: &[&str]) -> Result<String, String> {
    let out = Command::new("networksetup")
        .args(args)
        .output()
        .map_err(|e| format!("执行 networksetup 失败: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("networksetup {:?} 执行失败", args)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn detect_active_network_service() -> Result<String, String> {
    // 1. 通过默认路由找出活跃网卡（如 en0 / en5）
    let default_iface = Command::new("route")
        .args(["-n", "get", "default"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let text = String::from_utf8_lossy(&o.stdout);
            text.lines().find_map(|line| {
                let trimmed = line.trim();
                trimmed
                    .strip_prefix("interface:")
                    .map(|s| s.trim().to_string())
            })
        });

    // 2. 通过 hardwareports 把网卡名映射到网络服务名（如 en0 -> Wi-Fi）
    if let Some(iface) = default_iface {
        if let Ok(ports_out) = run_networksetup(&["-listallhardwareports"]) {
            let mut current_port: Option<String> = None;
            for line in ports_out.lines() {
                let trimmed = line.trim();
                if let Some(port) = trimmed.strip_prefix("Hardware Port:") {
                    current_port = Some(port.trim().to_string());
                } else if let Some(dev) = trimmed.strip_prefix("Device:") {
                    if dev.trim() == iface {
                        if let Some(port) = current_port.take() {
                            return Ok(port);
                        }
                    }
                }
            }
        }
    }

    // 3. 兜底：从可用服务列表里优先选择 Wi-Fi，否则选第一个未禁用服务
    let list_out = run_networksetup(&["-listallnetworkservices"])?;
    let services: Vec<String> = list_out
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('*'))
        .map(ToString::to_string)
        .collect();

    if let Some(wifi) = services.iter().find(|s| s.eq_ignore_ascii_case("Wi-Fi")) {
        return Ok(wifi.clone());
    }
    services
        .into_iter()
        .next()
        .ok_or_else(|| "未检测到可用的 macOS 网络服务".to_string())
}

fn parse_proxy_output(output: &str) -> (bool, String, u16) {
    let mut enabled = false;
    let mut server = String::new();
    let mut port = 0u16;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("Enabled:") {
            enabled = v.trim().eq_ignore_ascii_case("Yes");
        } else if let Some(v) = trimmed.strip_prefix("Server:") {
            server = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("Port:") {
            port = v.trim().parse::<u16>().unwrap_or(0);
        }
    }
    (enabled, server, port)
}

fn read_original_proxy(service: &str) -> Result<OriginalProxy, String> {
    let http_out = run_networksetup(&["-getwebproxy", service])?;
    let https_out = run_networksetup(&["-getsecurewebproxy", service])?;
    let (http_enabled, http_server, http_port) = parse_proxy_output(&http_out);
    let (https_enabled, https_server, https_port) = parse_proxy_output(&https_out);
    Ok(OriginalProxy {
        service: service.to_string(),
        http_enabled,
        http_server,
        http_port,
        https_enabled,
        https_server,
        https_port,
    })
}

fn enable_local_proxy(service: &str, port: u16) -> Result<(), String> {
    let port_str = port.to_string();
    run_networksetup(&["-setwebproxy", service, "127.0.0.1", &port_str])?;
    run_networksetup(&["-setsecurewebproxy", service, "127.0.0.1", &port_str])?;
    run_networksetup(&["-setwebproxystate", service, "on"])?;
    run_networksetup(&["-setsecurewebproxystate", service, "on"])?;
    Ok(())
}

/* ============================ 本地监听主流程 ============================ */

pub async fn start_capture_user_id(
    cert_dir: PathBuf,
    manager: Arc<MacosCaptureManager>,
) -> Result<String, String> {
    if !is_ca_trusted(&cert_dir) {
        return Err("请先完成第 1 步：安装并信任本地证书".to_string());
    }

    // 如果已有正在进行的监听，先取消
    manager.cancel();

    let server_config = build_target_server_config(&cert_dir)?;
    let client_config = build_client_config();
    let acceptor = TlsAcceptor::from(server_config);
    let connector = TlsConnector::from(client_config);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("启动本地监听端口失败: {}", e))?;
    let local_port = listener
        .local_addr()
        .map_err(|e| format!("获取本地监听端口失败: {}", e))?
        .port();

    let service = detect_active_network_service()?;
    let original = read_original_proxy(&service)?;
    let upstream = original.upstream_proxy(local_port);

    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    {
        let mut guard = manager
            .cancel_tx
            .lock()
            .map_err(|_| "监听状态锁异常".to_string())?;
        *guard = Some(cancel_tx);
    }
    {
        let mut guard = manager
            .active_backup
            .lock()
            .map_err(|_| "代理备份锁异常".to_string())?;
        *guard = Some(original);
    }

    // 只要离开作用域（无论成功/取消/超时/错误），自动恢复系统代理
    let _proxy_guard = ProxyGuard { manager: &manager };

    enable_local_proxy(&service, local_port)?;

    let (found_tx, mut found_rx) = oneshot::channel::<String>();
    let found_tx = Arc::new(Mutex::new(Some(found_tx)));

    let timeout = tokio::time::sleep(Duration::from_secs(CAPTURE_TIMEOUT_SECS));
    tokio::pin!(timeout);

    loop {
        tokio::select! {
            res = &mut found_rx => {
                return match res {
                    Ok(uid) => Ok(uid),
                    Err(_) => Err("监听通道意外关闭，请重试".to_string()),
                };
            }
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err("已取消监听获取".to_string());
                }
            }
            _ = &mut timeout => {
                return Err("监听超时（2 分钟内未捕获到体锻打卡请求），请在微信内重新打开或下拉刷新小程序后再试".to_string());
            }
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    let acceptor = acceptor.clone();
                    let connector = connector.clone();
                    let upstream = upstream.clone();
                    let found_tx = found_tx.clone();
                    tokio::spawn(async move {
                        let _ = handle_client(stream, acceptor, connector, upstream, found_tx).await;
                    });
                }
            }
        }
    }
}

async fn handle_client(
    mut client: TcpStream,
    acceptor: TlsAcceptor,
    connector: TlsConnector,
    upstream: Option<(String, u16)>,
    found_tx: Arc<Mutex<Option<oneshot::Sender<String>>>>,
) -> Result<(), String> {
    let mut header_buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        let n = client
            .read(&mut tmp)
            .await
            .map_err(|e| format!("读取代理请求失败: {}", e))?;
        if n == 0 {
            return Ok(());
        }
        header_buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&header_buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if header_buf.len() > 32 * 1024 {
            return Ok(());
        }
    };

    let header_text = String::from_utf8_lossy(&header_buf[..header_end]);
    let first_line = header_text.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target, 443);
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| format!("回复 CONNECT 失败: {}", e))?;

        if host.eq_ignore_ascii_case(TARGET_HOST) {
            handle_target_https(client, &host, port, acceptor, connector, upstream, found_tx)
                .await?;
        } else {
            let mut remote = connect_tunnel(&host, port, upstream.as_ref()).await?;
            let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
        }
        return Ok(());
    }

    // 普通明文 HTTP 请求：若指向目标域名则顺便尝试提取，随后按上游或直连转发
    if header_text.contains(TARGET_HOST) {
        if let Some(uid) = extract_user_id_from_bytes(&header_buf) {
            emit_found(&found_tx, uid);
        }
    }

    if let Some((up_host, up_port)) = upstream {
        let mut remote = TcpStream::connect((up_host.as_str(), up_port))
            .await
            .map_err(|e| format!("连接上游代理失败: {}", e))?;
        remote
            .write_all(&header_buf)
            .await
            .map_err(|e| format!("转发 HTTP 请求失败: {}", e))?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
    } else if let Some((host, port)) = extract_http_host(&header_text, target) {
        let mut remote = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| format!("连接目标服务器失败: {}", e))?;
        remote
            .write_all(&header_buf)
            .await
            .map_err(|e| format!("转发 HTTP 请求失败: {}", e))?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
    }
    Ok(())
}

async fn connect_tunnel(
    host: &str,
    port: u16,
    upstream: Option<&(String, u16)>,
) -> Result<TcpStream, String> {
    if let Some((up_host, up_port)) = upstream {
        let mut stream = TcpStream::connect((up_host.as_str(), *up_port))
            .await
            .map_err(|e| format!("连接上游代理失败: {}", e))?;
        let req = format!(
            "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Connection: Keep-Alive\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("向上游代理发送 CONNECT 失败: {}", e))?;

        let mut resp = Vec::with_capacity(512);
        let mut buf = [0u8; 256];
        loop {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| format!("读取上游代理响应失败: {}", e))?;
            if n == 0 {
                return Err("上游代理关闭了连接".to_string());
            }
            resp.extend_from_slice(&buf[..n]);
            if find_subslice(&resp, b"\r\n\r\n").is_some() {
                break;
            }
            if resp.len() > 8192 {
                return Err("上游代理响应头过长".to_string());
            }
        }
        let first_line = String::from_utf8_lossy(&resp);
        if !first_line.starts_with("HTTP/1.1 200") && !first_line.starts_with("HTTP/1.0 200") {
            return Err("上游代理拒绝了 CONNECT 隧道".to_string());
        }
        return Ok(stream);
    }

    TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("连接 {}:{} 失败: {}", host, port, e))
}

async fn handle_target_https(
    client: TcpStream,
    host: &str,
    port: u16,
    acceptor: TlsAcceptor,
    connector: TlsConnector,
    upstream: Option<(String, u16)>,
    found_tx: Arc<Mutex<Option<oneshot::Sender<String>>>>,
) -> Result<(), String> {
    let tls_client = acceptor
        .accept(client)
        .await
        .map_err(|e| format!("本地 TLS 握手失败（请确认已信任证书）: {}", e))?;

    let remote_tcp = connect_tunnel(host, port, upstream.as_ref()).await?;
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|e| format!("目标域名无效: {}", e))?;
    let tls_remote = connector
        .connect(server_name, remote_tcp)
        .await
        .map_err(|e| format!("连接上游 TLS 失败: {}", e))?;

    let (mut c_read, mut c_write) = tokio::io::split(tls_client);
    let (mut s_read, mut s_write) = tokio::io::split(tls_remote);

    let found_tx_req = found_tx.clone();
    let req_task = async move {
        let mut buf = [0u8; 8192];
        let mut window = Vec::with_capacity(16384);
        loop {
            let n = match c_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            append_rolling(&mut window, &buf[..n], 65536);
            if let Some(uid) = extract_user_id_from_bytes(&window) {
                emit_found(&found_tx_req, uid);
            }
            if s_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = s_write.shutdown().await;
    };

    let found_tx_resp = found_tx;
    let resp_task = async move {
        let mut buf = [0u8; 8192];
        let mut window = Vec::with_capacity(16384);
        loop {
            let n = match s_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            append_rolling(&mut window, &buf[..n], 65536);
            if let Some(uid) = extract_user_id_from_bytes(&window) {
                emit_found(&found_tx_resp, uid);
            }
            if c_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = c_write.shutdown().await;
    };

    tokio::join!(req_task, resp_task);
    Ok(())
}

fn emit_found(found_tx: &Arc<Mutex<Option<oneshot::Sender<String>>>>, uid: String) {
    if let Ok(mut guard) = found_tx.lock() {
        if let Some(tx) = guard.take() {
            let _ = tx.send(uid);
        }
    }
}

fn append_rolling(window: &mut Vec<u8>, chunk: &[u8], max_len: usize) {
    window.extend_from_slice(chunk);
    if window.len() > max_len {
        let drain_len = window.len() - max_len;
        window.drain(..drain_len);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn split_host_port(target: &str, default_port: u16) -> (String, u16) {
    if let Some((h, p)) = target.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return (h.to_string(), port);
        }
    }
    (target.to_string(), default_port)
}

fn extract_http_host(header_text: &str, target: &str) -> Option<(String, u16)> {
    if let Some(rest) = target.strip_prefix("http://") {
        let host_part = rest.split('/').next()?;
        return Some(split_host_port(host_part, 80));
    }
    for line in header_text.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Host") {
                return Some(split_host_port(v.trim(), 80));
            }
        }
    }
    None
}

/* ============================ userId 特征提取 ============================ */

fn is_valid_user_id(candidate: &str) -> bool {
    let len = candidate.len();
    if !(8..=64).contains(&len) {
        return false;
    }
    if matches!(
        candidate.to_ascii_lowercase().as_str(),
        "null" | "undefined" | "true" | "false" | "success"
    ) {
        return false;
    }
    candidate
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// 从 `cpapp.1lesson.cn` 的明文请求/响应字节中提取体锻打卡 `userId`。
pub fn extract_user_id_from_bytes(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);

    // 1. 表单或 Query 参数：userId=<id>
    for prefix in ["userId=", "userid="] {
        let mut rest = text.as_ref();
        while let Some(idx) = rest.find(prefix) {
            let after = &rest[idx + prefix.len()..];
            let token: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            if is_valid_user_id(&token) {
                return Some(token);
            }
            rest = after;
        }
    }

    // 2. JSON 字段："userId":"<id>" 或登录响应 {"data":"<32位id>"}
    for prefix in [r#""userId":""#, r#""userId": ""#, r#"{"data":""#, r#""data":""#] {
        let mut rest = text.as_ref();
        while let Some(idx) = rest.find(prefix) {
            let after = &rest[idx + prefix.len()..];
            if let Some(end) = after.find('"') {
                let candidate = &after[..end];
                // 对于泛化的 "data":"..."，额外要求长度更像 32 位凭证（16..=64）避免误匹配短提示词
                let ok = if prefix.contains("data") {
                    candidate.len() >= 16 && is_valid_user_id(candidate)
                } else {
                    is_valid_user_id(candidate)
                };
                if ok {
                    return Some(candidate.to_string());
                }
            }
            rest = after;
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::{extract_user_id_from_bytes, parse_proxy_output};

    #[test]
    fn extracts_user_id_from_form_body() {
        let req = b"POST /api/route/selectRoute HTTP/1.1\r\nHost: cpapp.1lesson.cn\r\n\r\nuserId=a1b2c3d4e5f60718293a4b5c6d7e8f90&other=1";
        assert_eq!(
            extract_user_id_from_bytes(req).as_deref(),
            Some("a1b2c3d4e5f60718293a4b5c6d7e8f90")
        );
    }

    #[test]
    fn extracts_user_id_from_login_json_data() {
        let resp = br#"HTTP/1.1 200 OK\r\n\r\n{"status":"success","data":"a1b2c3d4e5f60718293a4b5c6d7e8f90"}"#;
        assert_eq!(
            extract_user_id_from_bytes(resp).as_deref(),
            Some("a1b2c3d4e5f60718293a4b5c6d7e8f90")
        );
    }

    #[test]
    fn ignores_invalid_short_data_fields() {
        let resp = br#"{"status":"success","data":"ok"}"#;
        assert_eq!(extract_user_id_from_bytes(resp), None);
    }

    #[test]
    fn parses_networksetup_proxy_output() {
        let sample = "Enabled: Yes\nServer: 127.0.0.1\nPort: 7897\nAuthenticated Proxy Enabled: 0\n";
        assert_eq!(
            parse_proxy_output(sample),
            (true, "127.0.0.1".to_string(), 7897)
        );
    }
}
