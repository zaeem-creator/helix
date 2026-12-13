//! Streaming sentence-level TTS playback queue with instant barge-in / interrupt.
//!
//! Speaks `speech_chunk` sentences sequentially as they stream from `TurnRuntime` so
//! Helix starts talking mid-generation instead of waiting for the full turn to finish.
//! Primary engine: local Kokoro-82M (`models_url/tts`, e.g. `bm_george` at 1.1x).
//! Automatic fallback: native OS speech (`say` on macOS, PowerShell SAPI on Windows).

use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use serde_json::json;
use tokio::process::Command;
use tokio::sync::mpsc;

use helix_core::speech::clean_for_speech;

static WAV_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct TtsConfig {
    pub models_url: String,
    pub core_url: String,
    pub remote_token: String,
    pub voice: String,
    pub speed: f32,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            models_url: "http://127.0.0.1:7720".into(),
            core_url: String::new(),
            remote_token: String::new(),
            voice: "bm_george".into(),
            speed: 1.1,
        }
    }
}

#[derive(Clone)]
pub struct SpeechQueue {
    tx: mpsc::UnboundedSender<String>,
    speaking: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl SpeechQueue {
    pub fn spawn() -> Self {
        Self::spawn_with_config(TtsConfig::default())
    }

    pub fn spawn_with_config(cfg: TtsConfig) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let speaking = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));

        let sp = speaking.clone();
        let ca = cancelled.clone();
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(6))
                .build()
                .unwrap_or_default();
            while let Some(raw) = rx.recv().await {
                if ca.load(Ordering::SeqCst) {
                    continue;
                }
                let text = clean_for_speech(&raw);
                if text.is_empty() {
                    continue;
                }
                sp.store(true, Ordering::SeqCst);
                if !speak_kokoro(&client, &cfg, &text, &ca).await && !ca.load(Ordering::SeqCst) {
                    speak_os_fallback(&text, &ca).await;
                }
                sp.store(false, Ordering::SeqCst);
            }
        });

        Self {
            tx,
            speaking,
            cancelled,
        }
    }

    pub fn enqueue(&self, text: impl Into<String>) {
        self.cancelled.store(false, Ordering::SeqCst);
        let _ = self.tx.send(text.into());
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::SeqCst)
    }

    /// Barge-in / STOP: immediately stops active playback and drops queued chunks.
    pub fn interrupt(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

/// Request Kokoro-82M WAV bytes from local voice-models service (or Mac mini Core over
/// Tailscale when running on a Body node) and play with barge-in.
async fn speak_kokoro(
    client: &reqwest::Client,
    cfg: &TtsConfig,
    text: &str,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    let mut endpoints: Vec<(String, Option<&str>)> = Vec::new();
    let local = cfg.models_url.trim().trim_end_matches('/');
    if !local.is_empty() {
        endpoints.push((format!("{local}/tts"), None));
    }
    let core = cfg.core_url.trim().trim_end_matches('/');
    if !core.is_empty() {
        let tok = (!cfg.remote_token.trim().is_empty()).then_some(cfg.remote_token.trim());
        endpoints.push((format!("{core}/api/voice/tts"), tok));
    }
    if endpoints.is_empty() {
        return false;
    }

    let body = json!({
        "text": text,
        "voice": cfg.voice,
        "speed": cfg.speed,
    });
    let mut wav_opt = None;
    for (url, tok) in endpoints {
        let mut req = client.post(&url).json(&body);
        if let Some(t) = tok {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        if let Ok(r) = req.send().await
            && r.status().is_success()
            && let Ok(bytes) = r.bytes().await
            && bytes.len() >= 44
        {
            wav_opt = Some(bytes);
            break;
        }
    }
    let Some(wav) = wav_opt else {
        return false;
    };
    if cancelled.load(Ordering::SeqCst) {
        return true;
    }

    let seq = WAV_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("helix-tts-{}-{seq}.wav", std::process::id()));
    if std::fs::write(&tmp, &wav).is_err() {
        return false;
    }

    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("afplay");
        c.arg(&tmp);
        c
    } else if cfg!(windows) {
        let path_s = tmp.display().to_string().replace('\'', "''");
        let ps = format!("(New-Object Media.SoundPlayer '{path_s}').PlaySync()");
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &ps]);
        c
    } else {
        let mut c = Command::new("aplay");
        c.args(["-q", &tmp.display().to_string()]);
        c
    };

    run_interruptible(&mut cmd, cancelled).await;
    let _ = std::fs::remove_file(&tmp);
    true
}

async fn speak_os_fallback(text: &str, cancelled: &Arc<AtomicBool>) {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("say");
        c.args(["-r", "205", text]);
        c
    } else if cfg!(windows) {
        let safe = text.replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Speech; \
             $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             $s.Rate = 1; \
             $s.Speak('{safe}')"
        );
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &ps]);
        c
    } else {
        return;
    };

    run_interruptible(&mut cmd, cancelled).await;
}

async fn run_interruptible(cmd: &mut Command, cancelled: &Arc<AtomicBool>) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(mut child) = cmd.spawn() else {
        return;
    };

    loop {
        if cancelled.load(Ordering::SeqCst) {
            let _ = child.kill().await;
            let _ = child.wait().await;
            break;
        }
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    }
}
