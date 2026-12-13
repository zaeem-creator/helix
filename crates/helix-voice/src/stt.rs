//! Local Speech-to-Text (`mlx-whisper` / `whisper-large-v3-turbo`, with native `whisper-cli`
//! fallback), Silero VAD + openWakeWord scoring clients, and same-room wake arbitration.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::process::Command;

use crate::audio::{TARGET_SAMPLE_RATE, encode_wav_pcm16};

const HALLUCINATIONS: &[&str] = &[
    "thank you",
    "thanks for watching",
    "you",
    "bye",
    "...",
    "[blank_audio]",
];

pub fn clean_transcript(raw: &str) -> Option<String> {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = flat.trim();
    if trimmed.len() < 2 {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if HALLUCINATIONS.contains(&lower.as_str()) {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Deserialize)]
struct RemoteSttResp {
    ok: bool,
    #[serde(default)]
    text: String,
}

/// Transcribe 16 kHz mono audio via local `voice_models_server` (`whisper-large-v3-turbo`),
/// falling back to Mac mini Core over Tailscale (`/api/voice/stt`), then native `whisper-cli`.
pub async fn transcribe_utterance(
    samples_16k: &[f32],
    models_url: &str,
    core_url: &str,
    remote_token: &str,
    fallback_whisper_model: Option<&Path>,
) -> Result<Option<String>, String> {
    let wav = encode_wav_pcm16(samples_16k, TARGET_SAMPLE_RATE);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_default();

    let mut endpoints: Vec<(String, Option<&str>)> = Vec::new();
    let local = models_url.trim().trim_end_matches('/');
    if !local.is_empty() {
        endpoints.push((format!("{local}/stt"), None));
    }
    let core = core_url.trim().trim_end_matches('/');
    if !core.is_empty() {
        let tok = (!remote_token.trim().is_empty()).then_some(remote_token.trim());
        endpoints.push((format!("{core}/api/voice/stt"), tok));
    }

    for (url, tok) in endpoints {
        let mut req = client
            .post(&url)
            .header("Content-Type", "audio/wav")
            .body(wav.clone());
        if let Some(t) = tok {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        if let Ok(resp) = req.send().await
            && resp.status().is_success()
            && let Ok(parsed) = resp.json::<RemoteSttResp>().await
            && parsed.ok
        {
            return Ok(clean_transcript(&parsed.text));
        }
    }
    if let Some(model_path) = fallback_whisper_model {
        return transcribe_whisper_cli(samples_16k, model_path).await;
    }
    Err("stt_unavailable".into())
}

/// Transcribe 16 kHz mono audio using local `whisper-cli` (`whisper.cpp` Metal/CUDA).
pub async fn transcribe_whisper_cli(
    samples_16k: &[f32],
    model_path: &Path,
) -> Result<Option<String>, String> {
    let wav = encode_wav_pcm16(samples_16k, TARGET_SAMPLE_RATE);
    let tmp = std::env::temp_dir().join(format!("helix-utt-{}.wav", std::process::id()));
    std::fs::write(&tmp, wav).map_err(|e| format!("wav_write_failed:{e}"))?;

    let out = tokio::time::timeout(
        Duration::from_secs(20),
        Command::new("whisper-cli")
            .args([
                "-m",
                &model_path.display().to_string(),
                "-f",
                &tmp.display().to_string(),
                "--no-timestamps",
                "-l",
                "en",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output(),
    )
    .await;
    let _ = std::fs::remove_file(&tmp);

    let out = out
        .map_err(|_| "whisper_timeout".to_string())?
        .map_err(|e| format!("whisper_spawn_failed:{e}"))?;
    if !out.status.success() {
        return Err(format!("whisper_exit_{}", out.status.code().unwrap_or(-1)));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    Ok(clean_transcript(&raw))
}

#[derive(Debug, Clone, Deserialize)]
pub struct VadScore {
    pub prob: f32,
    pub is_speech: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WakeScore {
    pub score: f32,
    pub triggered: bool,
    #[serde(default)]
    pub model: String,
}

/// Convert f32 [-1.0, 1.0] samples to little-endian PCM16 bytes for Silero VAD / openWakeWord.
pub fn encode_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Score a 16 kHz mono frame with stateful Silero VAD v5 on the local voice-models service.
pub async fn score_silero_vad(
    client: &reqwest::Client,
    models_url: &str,
    samples_16k: &[f32],
    threshold: f32,
    reset: bool,
) -> Option<VadScore> {
    let base = models_url.trim().trim_end_matches('/');
    if base.is_empty() || samples_16k.is_empty() {
        return None;
    }
    let url = format!(
        "{base}/vad?threshold={threshold:.2}&reset={}",
        if reset { 1 } else { 0 }
    );
    let resp = client
        .post(url)
        .header("Content-Type", "application/octet-stream")
        .body(encode_pcm16_le(samples_16k))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<VadScore>().await.ok()
}

/// Score an 80 ms (1280-sample) 16 kHz mono frame with openWakeWord on the local service.
pub async fn score_wake_word(
    client: &reqwest::Client,
    models_url: &str,
    samples_16k: &[f32],
    threshold: f32,
    reset: bool,
) -> Option<WakeScore> {
    let base = models_url.trim().trim_end_matches('/');
    if base.is_empty() || samples_16k.is_empty() {
        return None;
    }
    let url = format!(
        "{base}/wake?threshold={threshold:.2}&reset={}",
        if reset { 1 } else { 0 }
    );
    let resp = client
        .post(url)
        .header("Content-Type", "application/octet-stream")
        .body(encode_pcm16_le(samples_16k))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<WakeScore>().await.ok()
}

#[derive(Debug, Deserialize)]
struct WakeClaimResp {
    winner: String,
    won: bool,
}

/// Ask Helix Core (`/api/wake/claim`) whether this node won the 80ms same-room wake race.
/// Fails open (`true`) if Core is unreachable so offline local voice still works.
pub async fn arbitrate_wake(core_url: &str, token: &str, node_name: &str, rms_db: f32) -> bool {
    let base = core_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return true;
    }
    let url = format!("{base}/api/wake/claim");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(250))
        .build()
        .unwrap_or_default();
    let mut req = client.post(&url).json(&json!({
        "node": node_name,
        "rms_db": rms_db,
    }));
    if !token.is_empty() {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    match req.send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<WakeClaimResp>()
            .await
            .map(|r| r.won || r.winner == node_name)
            .unwrap_or(true),
        _ => true,
    }
}
