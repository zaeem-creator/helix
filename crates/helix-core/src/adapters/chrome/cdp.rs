//! Persistent multiplexed Chrome DevTools Protocol transport and input dispatch.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sysinfo::{ProcessesToUpdate, System};
use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

pub(super) const CDP_HTTP_PORT: u16 = 9222;
const CDP_CONNECT_TIMEOUT: Duration = Duration::from_secs(25);
pub(super) const CDP_CMD_TIMEOUT: Duration = Duration::from_secs(15);

// Base64 helper

/// Decode standard base64 into raw bytes (ignores ASCII whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }

    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::with_capacity((cleaned.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in cleaned {
        if b == b'=' {
            break;
        }
        let v = val(b).ok_or_else(|| format!("invalid_base64_byte:{b}"))?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

// Discovery

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CdpCandidate {
    pub(super) source: String,
    pub(super) port: u16,
    ws_url: String,
}

pub(super) fn find_chrome_binary() -> Option<PathBuf> {
    let candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ]
    } else if cfg!(target_os = "macos") {
        &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"]
    } else {
        &["/usr/bin/google-chrome", "/usr/bin/chromium"]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

fn devtools_active_port_paths() -> Vec<(&'static str, PathBuf)> {
    let mut paths = Vec::new();
    if cfg!(windows) {
        if let Some(local) = dirs::data_local_dir() {
            paths.push((
                "chrome_main",
                local
                    .join("Google")
                    .join("Chrome")
                    .join("User Data")
                    .join("DevToolsActivePort"),
            ));
            paths.push((
                "chrome_beta",
                local
                    .join("Google")
                    .join("Chrome Beta")
                    .join("User Data")
                    .join("DevToolsActivePort"),
            ));
            paths.push((
                "chrome_canary",
                local
                    .join("Google")
                    .join("Chrome SxS")
                    .join("User Data")
                    .join("DevToolsActivePort"),
            ));
            paths.push((
                "edge_main",
                local
                    .join("Microsoft")
                    .join("Edge")
                    .join("User Data")
                    .join("DevToolsActivePort"),
            ));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = dirs::home_dir() {
            let app_sup = home.join("Library").join("Application Support");
            paths.push((
                "chrome_main",
                app_sup.join("Google/Chrome/DevToolsActivePort"),
            ));
            paths.push((
                "chrome_beta",
                app_sup.join("Google/Chrome Beta/DevToolsActivePort"),
            ));
            paths.push((
                "chrome_canary",
                app_sup.join("Google/Chrome Canary/DevToolsActivePort"),
            ));
            paths.push((
                "edge_main",
                app_sup.join("Microsoft Edge/DevToolsActivePort"),
            ));
        }
    } else if let Some(cfg) = dirs::config_dir() {
        paths.push(("chrome_main", cfg.join("google-chrome/DevToolsActivePort")));
        paths.push(("chromium_main", cfg.join("chromium/DevToolsActivePort")));
    }
    paths
}

pub(super) fn parse_devtools_active_port(raw: &str) -> Option<(u16, String)> {
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    if port == 0 {
        return None;
    }
    let ws_path = lines.next()?;
    if !ws_path.starts_with('/') {
        return None;
    }
    Some((port, format!("ws://127.0.0.1:{port}{ws_path}")))
}

pub(super) fn is_chrome_process_running() -> bool {
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    sys.processes().values().any(|p| {
        let name = p.name().to_string_lossy().to_lowercase();
        name == "chrome.exe" || name == "google chrome" || name == "chrome" || name == "chromium"
    })
}

fn cdp_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(1200))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn discover_http_cdp_candidate() -> Option<CdpCandidate> {
    let url = format!("http://127.0.0.1:{CDP_HTTP_PORT}/json/version");
    let resp = cdp_http_client().get(&url).send().await.ok()?;
    let val: Value = resp.json().await.ok()?;
    let ws_url = val.get("webSocketDebuggerUrl").and_then(Value::as_str)?;
    Some(CdpCandidate {
        source: "cdp_http_9222".into(),
        port: CDP_HTTP_PORT,
        ws_url: ws_url.to_string(),
    })
}

pub(super) async fn discover_cdp_candidates() -> Vec<CdpCandidate> {
    let mut out = Vec::new();
    for (label, path) in devtools_active_port_paths() {
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Some((port, ws_url)) = parse_devtools_active_port(&raw)
        {
            out.push(CdpCandidate {
                source: label.to_string(),
                port,
                ws_url,
            });
        }
    }
    if let Some(http_cand) = discover_http_cdp_candidate().await
        && !out.iter().any(|c| c.ws_url == http_cand.ws_url)
    {
        out.push(http_cand);
    }
    out
}

// Persistent CDP Client

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

enum OutgoingMsg {
    Text(String),
    Pong(Vec<u8>),
}

pub(super) struct CdpSession {
    tx: mpsc::UnboundedSender<OutgoingMsg>,
    pending: PendingMap,
    target_sessions: Arc<Mutex<HashMap<String, String>>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    pub(super) source: String,
    pub(super) port: u16,
}

impl CdpSession {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    async fn send_raw(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if !self.is_alive() {
            return Err("cdp_connection_closed".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (otx, orx) = oneshot::channel();
        self.pending.lock().await.insert(id, otx);

        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("sessionId".into(), json!(sid));
        }

        if self
            .tx
            .send(OutgoingMsg::Text(payload.to_string()))
            .is_err()
        {
            self.pending.lock().await.remove(&id);
            self.alive.store(false, Ordering::Release);
            return Err("cdp_connection_closed".into());
        }

        match tokio::time::timeout(timeout, orx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("cdp_connection_closed".into()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!("cdp_timeout:{method}"))
            }
        }
    }

    async fn send_browser(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.send_raw(None, method, params, timeout).await
    }

    async fn ensure_target_session(&self, target_id: &str) -> Result<String, String> {
        if let Some(sid) = self.target_sessions.lock().await.get(target_id).cloned() {
            return Ok(sid);
        }
        let attached = self
            .send_browser(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                Duration::from_secs(10),
            )
            .await?;
        let sid = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| "cdp_attach_missing_session_id".to_string())?
            .to_string();
        self.target_sessions
            .lock()
            .await
            .insert(target_id.to_string(), sid.clone());
        Ok(sid)
    }

    async fn send_target(
        &self,
        target_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let sid = self.ensure_target_session(target_id).await?;
        match self
            .send_raw(Some(&sid), method, params.clone(), timeout)
            .await
        {
            Ok(v) => Ok(v),
            Err(e)
                if e.contains("Session with given id not found")
                    || e.contains("Not attached")
                    || e.contains("-32001") =>
            {
                self.target_sessions.lock().await.remove(target_id);
                let sid2 = self.ensure_target_session(target_id).await?;
                self.send_raw(Some(&sid2), method, params, timeout).await
            }
            Err(e) => Err(e),
        }
    }
}

fn format_cdp_error(err: &Value) -> String {
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("cdp_error");
    format!("cdp_error({code}): {msg}")
}

pub(super) struct CdpManager {
    conn: Mutex<Option<Arc<CdpSession>>>,
    active_target: RwLock<Option<String>>,
}

impl CdpManager {
    fn new() -> Self {
        Self {
            conn: Mutex::new(None),
            active_target: RwLock::new(None),
        }
    }

    pub(super) async fn current_alive(&self) -> Option<Arc<CdpSession>> {
        let guard = self.conn.lock().await;
        guard.as_ref().filter(|s| s.is_alive()).cloned()
    }

    async fn invalidate(&self, failed: &Arc<CdpSession>) {
        failed.alive.store(false, Ordering::Release);
        let mut guard = self.conn.lock().await;
        if let Some(cur) = guard.as_ref()
            && Arc::ptr_eq(cur, failed)
        {
            *guard = None;
        }
    }

    async fn connect(&self) -> Result<Arc<CdpSession>, String> {
        let mut guard = self.conn.lock().await;
        if let Some(existing) = guard.as_ref()
            && existing.is_alive()
        {
            return Ok(existing.clone());
        }

        let candidates = discover_cdp_candidates().await;
        if candidates.is_empty() {
            return Err("chrome_remote_debugging_disabled: No DevToolsActivePort or port 9222 endpoint found. Open chrome://inspect/#remote-debugging in Chrome and check Enable remote debugging.".into());
        }

        let mut last_err = String::new();
        for cand in candidates {
            debug!(
                "chrome cdp: connecting to {} ({})",
                cand.ws_url, cand.source
            );
            let connect_res = tokio::time::timeout(
                CDP_CONNECT_TIMEOUT,
                tokio_tungstenite::connect_async(&cand.ws_url),
            )
            .await;

            let ws = match connect_res {
                Ok(Ok((ws, _))) => ws,
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    warn!("chrome cdp: connect failed for {}: {msg}", cand.source);
                    last_err = format!("cdp_connect_failed({}): {msg}", cand.source);
                    continue;
                }
                Err(_) => {
                    return Err("chrome_approval_timeout: Chrome is waiting for you to click Allow on the remote debugging permission prompt in your Chrome window. Click Allow once and retry.".into());
                }
            };

            let (mut ws_sink, mut ws_stream) = ws.split();
            let (tx, mut rx) = mpsc::unbounded_channel::<OutgoingMsg>();
            let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
            let target_sessions: Arc<Mutex<HashMap<String, String>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let alive = Arc::new(AtomicBool::new(true));

            // Writer task with periodic keepalive Ping.
            let alive_w = alive.clone();
            tokio::spawn(async move {
                let mut ping_iv = tokio::time::interval(Duration::from_secs(25));
                ping_iv.tick().await;
                loop {
                    tokio::select! {
                        msg = rx.recv() => {
                            let Some(msg) = msg else { break; };
                            let frame = match msg {
                                OutgoingMsg::Text(t) => Message::Text(t.into()),
                                OutgoingMsg::Pong(b) => Message::Pong(b.into()),
                            };
                            if ws_sink.send(frame).await.is_err() {
                                break;
                            }
                        }
                        _ = ping_iv.tick() => {
                            if ws_sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                alive_w.store(false, Ordering::Release);
            });

            // Reader task demultiplexing CDP responses and target lifecycle events.
            let pending_r = pending.clone();
            let sessions_r = target_sessions.clone();
            let alive_r = alive.clone();
            let tx_r = tx.clone();
            tokio::spawn(async move {
                while let Some(frame) = ws_stream.next().await {
                    match frame {
                        Ok(Message::Text(txt)) => {
                            let Ok(v) = serde_json::from_str::<Value>(&txt) else {
                                continue;
                            };
                            if let Some(id) = v.get("id").and_then(Value::as_u64) {
                                if let Some(sender) = pending_r.lock().await.remove(&id) {
                                    let outcome = if let Some(err) = v.get("error") {
                                        Err(format_cdp_error(err))
                                    } else {
                                        Ok(v.get("result").cloned().unwrap_or(Value::Null))
                                    };
                                    let _ = sender.send(outcome);
                                }
                            } else if let Some(method) = v.get("method").and_then(Value::as_str) {
                                match method {
                                    "Target.detachedFromTarget" => {
                                        if let Some(sid) =
                                            v.pointer("/params/sessionId").and_then(Value::as_str)
                                        {
                                            sessions_r
                                                .lock()
                                                .await
                                                .retain(|_, existing| existing != sid);
                                        }
                                    }
                                    "Target.targetDestroyed" => {
                                        if let Some(tid) =
                                            v.pointer("/params/targetId").and_then(Value::as_str)
                                        {
                                            sessions_r.lock().await.remove(tid);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(Message::Ping(data)) => {
                            let _ = tx_r.send(OutgoingMsg::Pong(data.to_vec()));
                        }
                        Ok(Message::Close(_)) | Err(_) => break,
                        _ => {}
                    }
                }
                alive_r.store(false, Ordering::Release);
                let mut map = pending_r.lock().await;
                for (_, sender) in map.drain() {
                    let _ = sender.send(Err("cdp_connection_closed".into()));
                }
                sessions_r.lock().await.clear();
            });

            let session = Arc::new(CdpSession {
                tx,
                pending,
                target_sessions,
                next_id: AtomicU64::new(1),
                alive,
                source: cand.source.clone(),
                port: cand.port,
            });

            // Verify handshake (Chrome may hold first CDP command until user clicks Allow).
            match session
                .send_browser("Browser.getVersion", json!({}), CDP_CONNECT_TIMEOUT)
                .await
            {
                Ok(ver) => {
                    let product = ver
                        .get("product")
                        .and_then(Value::as_str)
                        .unwrap_or("Chrome");
                    info!(
                        "chrome cdp: persistent session attached ({}, port {}, {})",
                        cand.source, cand.port, product
                    );
                    *guard = Some(session.clone());
                    return Ok(session);
                }
                Err(e) if e.starts_with("cdp_timeout:") => {
                    session.alive.store(false, Ordering::Release);
                    return Err("chrome_approval_timeout: Chrome is waiting for you to click Allow on the remote debugging permission prompt in your Chrome window. Click Allow once and retry.".into());
                }
                Err(e) if e == "cdp_connection_closed" => {
                    session.alive.store(false, Ordering::Release);
                    return Err("chrome_approval_denied: Chrome closed the debugging connection (Cancel/Deny clicked or Chrome closed). Retry and click Allow in Chrome.".into());
                }
                Err(e) => {
                    session.alive.store(false, Ordering::Release);
                    last_err = e;
                }
            }
        }

        if last_err.is_empty() {
            Err("chrome_not_running".into())
        } else {
            Err(last_err)
        }
    }

    pub(super) async fn call_browser(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let sess = self.connect().await?;
        match sess.send_browser(method, params.clone(), timeout).await {
            Ok(v) => Ok(v),
            Err(e) if e == "cdp_connection_closed" => {
                self.invalidate(&sess).await;
                let sess2 = self.connect().await?;
                sess2.send_browser(method, params, timeout).await
            }
            Err(e) => Err(e),
        }
    }

    pub(super) async fn call_target(
        &self,
        target_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let sess = self.connect().await?;
        match sess
            .send_target(target_id, method, params.clone(), timeout)
            .await
        {
            Ok(v) => Ok(v),
            Err(e) if e == "cdp_connection_closed" => {
                self.invalidate(&sess).await;
                let sess2 = self.connect().await?;
                sess2.send_target(target_id, method, params, timeout).await
            }
            Err(e) => Err(e),
        }
    }

    pub(super) async fn set_active_target(&self, target_id: String) {
        *self.active_target.write().await = Some(target_id);
    }

    pub(super) async fn get_active_target(&self) -> Option<String> {
        self.active_target.read().await.clone()
    }

    pub(super) async fn clear_active_if(&self, target_id: &str) {
        let mut w = self.active_target.write().await;
        if w.as_deref() == Some(target_id) {
            *w = None;
        }
    }
}

pub(super) fn cdp() -> &'static CdpManager {
    static MANAGER: OnceLock<CdpManager> = OnceLock::new();
    MANAGER.get_or_init(CdpManager::new)
}

// Tab Listing & Selection

#[derive(Debug, Clone)]
pub(super) struct TabInfo {
    pub(super) target_id: String,
    pub(super) title: String,
    pub(super) url: String,
}

pub(super) async fn list_page_tabs() -> Result<Vec<TabInfo>, String> {
    let res = cdp()
        .call_browser("Target.getTargets", json!({}), CDP_CMD_TIMEOUT)
        .await?;
    let infos = res
        .get("targetInfos")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut tabs = Vec::new();
    for info in infos {
        if info.get("type").and_then(Value::as_str) != Some("page") {
            continue;
        }
        let target_id = info
            .get("targetId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if target_id.is_empty() {
            continue;
        }
        let title = info
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let url = info
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        tabs.push(TabInfo {
            target_id,
            title,
            url,
        });
    }
    Ok(tabs)
}

fn is_internal_chrome_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    lower.starts_with("chrome://")
        || lower.starts_with("devtools://")
        || lower.starts_with("chrome-extension://")
        || lower.starts_with("edge://")
        || lower == "about:blank"
}

pub(super) fn pick_tab_from_list(
    tabs: &[TabInfo],
    params: &Value,
    remembered_active: Option<&str>,
) -> Result<TabInfo, String> {
    if tabs.is_empty() {
        return Err("no_open_tabs".into());
    }

    if let Some(tid) = params
        .get("target_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(found) = tabs
            .iter()
            .find(|t| t.target_id == tid || (tid.len() >= 8 && t.target_id.starts_with(tid)))
        {
            return Ok(found.clone());
        }
        return Err(format!("tab_not_found:target_id={tid}"));
    }

    let url_q = params
        .get("url_contains")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let title_q = params
        .get("title_contains")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());

    if url_q.is_some() || title_q.is_some() {
        if let Some(found) = tabs.iter().find(|t| {
            let url_ok = url_q
                .as_deref()
                .is_none_or(|q| t.url.to_lowercase().contains(q));
            let title_ok = title_q
                .as_deref()
                .is_none_or(|q| t.title.to_lowercase().contains(q));
            url_ok && title_ok
        }) {
            return Ok(found.clone());
        }
        return Err("tab_not_found:no_matching_url_or_title".into());
    }

    if let Some(idx) = params
        .get("tab")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
    {
        return tabs
            .get(idx)
            .cloned()
            .ok_or_else(|| format!("tab_index_out_of_range:{idx}"));
    }

    if let Some(active_id) = remembered_active
        && let Some(found) = tabs.iter().find(|t| t.target_id == active_id)
    {
        return Ok(found.clone());
    }

    if let Some(web_tab) = tabs.iter().find(|t| !is_internal_chrome_url(&t.url)) {
        return Ok(web_tab.clone());
    }

    Ok(tabs[0].clone())
}

pub(super) async fn resolve_target(params: &Value) -> Result<TabInfo, String> {
    let tabs = list_page_tabs().await?;
    let active = cdp().get_active_target().await;
    let tab = pick_tab_from_list(&tabs, params, active.as_deref())?;
    cdp().set_active_target(tab.target_id.clone()).await;
    Ok(tab)
}

// JS / Input Helpers

pub(super) async fn eval_in_target(target_id: &str, expression: &str) -> Result<Value, String> {
    let res = cdp()
        .call_target(
            target_id,
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true,
            }),
            CDP_CMD_TIMEOUT,
        )
        .await?;
    if let Some(exc) = res.get("exceptionDetails") {
        let desc = exc
            .pointer("/exception/description")
            .or_else(|| exc.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("js_exception");
        return Err(format!("js_exception:{desc}"));
    }
    Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

pub(super) async fn dispatch_mouse_click(
    target_id: &str,
    x: f64,
    y: f64,
    button: &str,
    double_click: bool,
) -> Result<(), String> {
    let btn = match button {
        "right" => "right",
        "middle" => "middle",
        _ => "left",
    };
    let buttons_mask = match btn {
        "right" => 2,
        "middle" => 4,
        _ => 1,
    };

    cdp()
        .call_target(
            target_id,
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y }),
            CDP_CMD_TIMEOUT,
        )
        .await?;

    let clicks = if double_click { 2 } else { 1 };
    for click_count in 1..=clicks {
        cdp()
            .call_target(
                target_id,
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": x,
                    "y": y,
                    "button": btn,
                    "buttons": buttons_mask,
                    "clickCount": click_count,
                }),
                CDP_CMD_TIMEOUT,
            )
            .await?;
        cdp()
            .call_target(
                target_id,
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": x,
                    "y": y,
                    "button": btn,
                    "buttons": 0,
                    "clickCount": click_count,
                }),
                CDP_CMD_TIMEOUT,
            )
            .await?;
    }
    Ok(())
}

struct KeySpec {
    key: String,
    code: String,
    vk: u32,
    text: Option<String>,
}

fn resolve_key_spec(raw: &str) -> KeySpec {
    let trimmed = raw.trim();
    match trimmed.to_lowercase().as_str() {
        "enter" | "return" => KeySpec {
            key: "Enter".into(),
            code: "Enter".into(),
            vk: 13,
            text: Some("\r".into()),
        },
        "tab" => KeySpec {
            key: "Tab".into(),
            code: "Tab".into(),
            vk: 9,
            text: None,
        },
        "escape" | "esc" => KeySpec {
            key: "Escape".into(),
            code: "Escape".into(),
            vk: 27,
            text: None,
        },
        "backspace" => KeySpec {
            key: "Backspace".into(),
            code: "Backspace".into(),
            vk: 8,
            text: None,
        },
        "delete" | "del" => KeySpec {
            key: "Delete".into(),
            code: "Delete".into(),
            vk: 46,
            text: None,
        },
        "space" | " " => KeySpec {
            key: " ".into(),
            code: "Space".into(),
            vk: 32,
            text: Some(" ".into()),
        },
        "arrowup" | "up" => KeySpec {
            key: "ArrowUp".into(),
            code: "ArrowUp".into(),
            vk: 38,
            text: None,
        },
        "arrowdown" | "down" => KeySpec {
            key: "ArrowDown".into(),
            code: "ArrowDown".into(),
            vk: 40,
            text: None,
        },
        "arrowleft" | "left" => KeySpec {
            key: "ArrowLeft".into(),
            code: "ArrowLeft".into(),
            vk: 37,
            text: None,
        },
        "arrowright" | "right" => KeySpec {
            key: "ArrowRight".into(),
            code: "ArrowRight".into(),
            vk: 39,
            text: None,
        },
        "home" => KeySpec {
            key: "Home".into(),
            code: "Home".into(),
            vk: 36,
            text: None,
        },
        "end" => KeySpec {
            key: "End".into(),
            code: "End".into(),
            vk: 35,
            text: None,
        },
        "pageup" => KeySpec {
            key: "PageUp".into(),
            code: "PageUp".into(),
            vk: 33,
            text: None,
        },
        "pagedown" => KeySpec {
            key: "PageDown".into(),
            code: "PageDown".into(),
            vk: 34,
            text: None,
        },
        _ => {
            if trimmed.chars().count() == 1 {
                let ch = trimmed.chars().next().unwrap_or(' ');
                let upper = ch.to_ascii_uppercase();
                let code = if ch.is_ascii_alphabetic() {
                    format!("Key{upper}")
                } else if ch.is_ascii_digit() {
                    format!("Digit{ch}")
                } else {
                    trimmed.to_string()
                };
                let vk = if ch.is_ascii_alphanumeric() {
                    upper as u32
                } else {
                    0
                };
                KeySpec {
                    key: trimmed.to_string(),
                    code,
                    vk,
                    text: Some(trimmed.to_string()),
                }
            } else {
                KeySpec {
                    key: trimmed.to_string(),
                    code: trimmed.to_string(),
                    vk: 0,
                    text: None,
                }
            }
        }
    }
}

pub(super) async fn dispatch_key_press(
    target_id: &str,
    key_name: &str,
    ctrl: bool,
    shift: bool,
    alt: bool,
    meta: bool,
) -> Result<(), String> {
    let spec = resolve_key_spec(key_name);
    let mut modifiers: u32 = 0;
    if alt {
        modifiers |= 1;
    }
    if ctrl {
        modifiers |= 2;
    }
    if meta {
        modifiers |= 4;
    }
    if shift {
        modifiers |= 8;
    }

    let emit_text = !(ctrl || alt || meta) && spec.text.is_some();
    let down_type = if emit_text { "keyDown" } else { "rawKeyDown" };

    let mut down = json!({
        "type": down_type,
        "key": spec.key,
        "code": spec.code,
        "windowsVirtualKeyCode": spec.vk,
        "nativeVirtualKeyCode": spec.vk,
        "modifiers": modifiers,
    });
    if emit_text
        && let Some(t) = &spec.text
        && let Some(obj) = down.as_object_mut()
    {
        obj.insert("text".into(), json!(t));
        obj.insert("unmodifiedText".into(), json!(t));
    }

    cdp()
        .call_target(target_id, "Input.dispatchKeyEvent", down, CDP_CMD_TIMEOUT)
        .await?;

    let up = json!({
        "type": "keyUp",
        "key": spec.key,
        "code": spec.code,
        "windowsVirtualKeyCode": spec.vk,
        "nativeVirtualKeyCode": spec.vk,
        "modifiers": modifiers,
    });
    cdp()
        .call_target(target_id, "Input.dispatchKeyEvent", up, CDP_CMD_TIMEOUT)
        .await?;
    Ok(())
}
