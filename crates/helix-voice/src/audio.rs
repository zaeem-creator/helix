//! Native cross-platform audio capture (`cpal`: WASAPI on Windows, CoreAudio on macOS),
//! RMS dB metering, 16 kHz mono resampling, energy VAD, and WAV PCM16 encoding.

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Compute RMS dB (roughly -90 dB silence to 0 dB full-scale) for wake arbitration and VAD.
pub fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -90.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if rms <= 1e-6 {
        -90.0
    } else {
        (20.0 * rms.log10()) as f32
    }
}

/// Linear downsample from `src_rate` multi-channel PCM into 16 kHz mono `f32`.
pub fn to_16k_mono(input: &[f32], channels: usize, src_rate: u32) -> Vec<f32> {
    if input.is_empty() || channels == 0 || src_rate == 0 {
        return Vec::new();
    }
    let mono: Vec<f32> = if channels == 1 {
        input.to_vec()
    } else {
        input
            .chunks(channels)
            .map(|frame| frame.iter().copied().sum::<f32>() / frame.len() as f32)
            .collect()
    };
    if src_rate == TARGET_SAMPLE_RATE {
        return mono;
    }
    let ratio = src_rate as f64 / TARGET_SAMPLE_RATE as f64;
    let out_len = ((mono.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = mono.get(idx).copied().unwrap_or(0.0);
        let b = mono.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// Encode 16 kHz mono f32 samples into a standard RIFF WAV PCM16 byte buffer.
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // Mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let clamped = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        buf.extend_from_slice(&clamped.to_le_bytes());
    }
    buf
}

#[derive(Debug, Clone)]
pub struct CapturedUtterance {
    pub samples_16k: Vec<f32>,
    pub peak_rms_db: f32,
    pub duration_ms: u64,
}

/// List all available microphone input device names on this machine.
pub fn list_input_devices() -> Result<Vec<String>> {
    let host = cpal::default_host();
    let devices = host
        .input_devices()
        .context("failed enumerating audio input devices")?;
    let mut names = Vec::new();
    for dev in devices {
        if let Ok(name) = dev.name() {
            names.push(name);
        }
    }
    Ok(names)
}

/// Resolve an input device by optional 1-based index (e.g. "2") or case-insensitive substring
/// (e.g. "SIMGOT"), falling back to the OS default input device.
pub fn select_input_device(selector: Option<&str>) -> Result<(cpal::Device, String)> {
    let host = cpal::default_host();
    let wanted = selector.map(str::trim).filter(|s| !s.is_empty());
    if let Some(sel) = wanted {
        let devices: Vec<(cpal::Device, String)> = host
            .input_devices()
            .context("failed enumerating audio input devices")?
            .filter_map(|d| d.name().ok().map(|n| (d, n)))
            .collect();
        if let Ok(idx) = sel.parse::<usize>()
            && idx >= 1
            && idx <= devices.len()
        {
            return Ok(devices.into_iter().nth(idx - 1).expect("valid idx"));
        }
        let needle = sel.to_lowercase();
        if let Some(found) = devices
            .into_iter()
            .find(|(_, name)| name.to_lowercase().contains(&needle))
        {
            return Ok(found);
        }
        anyhow::bail!("no input microphone matched '{sel}' (run `helix voice --list-mics`)");
    }
    let dev = host
        .default_input_device()
        .context("no default input microphone found")?;
    let name = dev.name().unwrap_or_else(|_| "Default Microphone".into());
    Ok((dev, name))
}

/// Capture one spoken utterance from the default input mic.
pub fn record_utterance(
    start_timeout: Duration,
    end_of_speech_ms: u32,
    max_duration: Duration,
    speech_threshold_db: f32,
    cancel: Arc<AtomicBool>,
) -> Result<Option<CapturedUtterance>> {
    record_utterance_from(
        None,
        start_timeout,
        end_of_speech_ms,
        max_duration,
        speech_threshold_db,
        cancel,
    )
}

/// Capture one spoken utterance from a chosen microphone (or default) with a 300 ms pre-roll
/// buffer so the opening syllable ("Hey...") is never clipped.
pub fn record_utterance_from(
    device_selector: Option<&str>,
    start_timeout: Duration,
    end_of_speech_ms: u32,
    max_duration: Duration,
    speech_threshold_db: f32,
    cancel: Arc<AtomicBool>,
) -> Result<Option<CapturedUtterance>> {
    let (device, _dev_name) = select_input_device(device_selector)?;
    let cfg = device.default_input_config()?;
    let channels = cfg.channels() as usize;
    let sample_rate = cfg.sample_rate().0;
    let preroll_cap = ((sample_rate as usize) * channels * 3) / 10; // ~300 ms pre-roll

    let raw_buf: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let buf_cb = raw_buf.clone();
    let preroll: Arc<Mutex<VecDeque<f32>>> =
        Arc::new(Mutex::new(VecDeque::with_capacity(preroll_cap)));
    let preroll_cb = preroll.clone();
    let heard_speech = Arc::new(AtomicBool::new(false));
    let heard_cb = heard_speech.clone();
    let last_voice = Arc::new(Mutex::new(Instant::now()));
    let last_cb = last_voice.clone();
    let peak_db = Arc::new(Mutex::new(-90.0f32));
    let peak_cb = peak_db.clone();

    let stream = device.build_input_stream(
        &cfg.into(),
        move |data: &[f32], _| {
            let db = rms_db(data);
            let was_heard = heard_cb.load(Ordering::SeqCst);
            if db > speech_threshold_db {
                if !was_heard {
                    // Flush pre-roll into main buffer so leading syllables are preserved
                    let mut pre = preroll_cb.lock().expect("preroll");
                    let mut out = buf_cb.lock().expect("audio buf");
                    out.extend(pre.drain(..));
                    heard_cb.store(true, Ordering::SeqCst);
                }
                *last_cb.lock().expect("voice ts") = Instant::now();
                let mut pk = peak_cb.lock().expect("peak db");
                if db > *pk {
                    *pk = db;
                }
            }
            if heard_cb.load(Ordering::SeqCst) {
                buf_cb.lock().expect("audio buf").extend_from_slice(data);
            } else {
                let mut pre = preroll_cb.lock().expect("preroll");
                pre.extend(data.iter().copied());
                if pre.len() > preroll_cap {
                    let excess = pre.len() - preroll_cap;
                    pre.drain(..excess);
                }
            }
        },
        |err| tracing::warn!("cpal input stream error: {err}"),
        None,
    )?;

    stream.play()?;
    let started = Instant::now();
    let quiet_limit = Duration::from_millis(u64::from(end_of_speech_ms.clamp(350, 2500)));

    loop {
        if cancel.load(Ordering::SeqCst) {
            drop(stream);
            return Ok(None);
        }
        let now = Instant::now();
        let has_speech = heard_speech.load(Ordering::SeqCst);
        if !has_speech && now.duration_since(started) >= start_timeout {
            drop(stream);
            return Ok(None);
        }
        if has_speech {
            let quiet_for = now.duration_since(*last_voice.lock().expect("voice ts"));
            if quiet_for >= quiet_limit || now.duration_since(started) >= max_duration {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    drop(stream);
    let raw = std::mem::take(&mut *raw_buf.lock().expect("audio buf"));
    let samples_16k = to_16k_mono(&raw, channels, sample_rate);
    if samples_16k.len() < (TARGET_SAMPLE_RATE as usize / 4) {
        return Ok(None);
    }
    let duration_ms = (samples_16k.len() as u64 * 1000) / u64::from(TARGET_SAMPLE_RATE);
    Ok(Some(CapturedUtterance {
        samples_16k,
        peak_rms_db: *peak_db.lock().expect("peak db"),
        duration_ms,
    }))
}
