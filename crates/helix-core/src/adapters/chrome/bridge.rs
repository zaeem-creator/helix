//! Local WebSocket bridge for the Manifest V3 Helix Chrome Extension.
//!
//! When the extension connects to `ws://127.0.0.1:<port>/ws/chrome`, all `chrome.*`
//! tools route through this bridge first (zero remote-debugging approval popups),
//! falling back to the direct `DevToolsActivePort` CDP transport if disconnected.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use tracing::{info, warn};

type PendingMap = HashMap<String, oneshot::Sender<Value>>;

pub struct ExtensionBridge {
    connected: AtomicBool,
    tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    pending: Mutex<PendingMap>,
    version: RwLock<String>,
    conn_seq: AtomicU64,
    req_seq: AtomicU64,
}

impl ExtensionBridge {
    fn new() -> Self {
        Self {
            connected: AtomicBool::new(false),
            tx: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            version: RwLock::new(String::new()),
            conn_seq: AtomicU64::new(0),
            req_seq: AtomicU64::new(0),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub async fn version(&self) -> String {
        self.version.read().await.clone()
    }

    /// Register an active extension WebSocket sender and return its connection sequence ID.
    pub async fn attach(&self, tx: mpsc::UnboundedSender<String>, version: String) -> u64 {
        let seq = self.conn_seq.fetch_add(1, Ordering::AcqRel) + 1;
        *self.tx.lock().await = Some(tx);
        *self.version.write().await = version.clone();
        self.connected.store(true, Ordering::Release);
        info!("chrome extension bridge connected (v{version}, conn #{seq})");
        seq
    }

    /// Detach only if `seq` is still the active connection (avoids stale disconnect races).
    pub async fn detach(&self, seq: u64) {
        if self.conn_seq.load(Ordering::Acquire) != seq {
            return;
        }
        self.connected.store(false, Ordering::Release);
        *self.tx.lock().await = None;
        let mut pending = self.pending.lock().await;
        for (_, sender) in pending.drain() {
            let _ = sender.send(json!({
                "ok": false,
                "error": "chrome_extension_disconnected"
            }));
        }
        warn!("chrome extension bridge disconnected (conn #{seq})");
    }

    /// Deliver an incoming `rpc_result` JSON message from the extension.
    pub async fn handle_result(&self, id: &str, result: Value) {
        if let Some(sender) = self.pending.lock().await.remove(id) {
            let _ = sender.send(result);
        }
    }

    /// Invoke a browser action on the connected Chrome extension.
    pub async fn call(
        &self,
        action: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let tx = {
            let guard = self.tx.lock().await;
            guard
                .as_ref()
                .cloned()
                .ok_or_else(|| "chrome_extension_disconnected".to_string())?
        };

        let req_id = format!("ext_{}", self.req_seq.fetch_add(1, Ordering::Relaxed) + 1);
        let (otx, orx) = oneshot::channel();
        self.pending.lock().await.insert(req_id.clone(), otx);

        let frame = json!({
            "type": "rpc_call",
            "id": req_id,
            "action": action,
            "params": params,
        });
        if tx.send(frame.to_string()).is_err() {
            self.pending.lock().await.remove(&req_id);
            return Err("chrome_extension_send_failed".into());
        }

        match tokio::time::timeout(timeout, orx).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_)) => Err("chrome_extension_disconnected".into()),
            Err(_) => {
                self.pending.lock().await.remove(&req_id);
                Err(format!("chrome_extension_timeout:{action}"))
            }
        }
    }
}

pub fn extension_bridge() -> &'static Arc<ExtensionBridge> {
    static BRIDGE: OnceLock<Arc<ExtensionBridge>> = OnceLock::new();
    BRIDGE.get_or_init(|| Arc::new(ExtensionBridge::new()))
}
