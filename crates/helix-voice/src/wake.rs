//! Always-listening hands-free "Hey Helix" wake loop with microphone picker,
//! same-room wake arbitration, speaker gating, and automatic open-mic follow-ups.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::Result;

use crate::VoiceSession;
use crate::audio::{record_utterance_from, select_input_device};
use crate::stt::{arbitrate_wake, transcribe_utterance};

const DEFAULT_WAKE_ALIASES: &[&str] = &[
    "hey helix",
    "hi helix",
    "ok helix",
    "okay helix",
    "hey healix",
    "hey heliks",
    "hey felix",
    "helix",
];

/// Normalize text into lowercase alphanumeric words for robust wake-phrase matching.
fn clean_lead_punct(s: &str) -> &str {
    s.trim_start_matches(|c: char| !c.is_alphanumeric())
}

/// If `transcript` starts with a wake phrase ("Hey Helix..."), return `Some(remainder)`.
/// - `"Hey Helix, check my printers"` -> `Some("check my printers")`
/// - `"Hey Helix"` -> `Some("")` (two-step wake: open mic for the command)
/// - `"what time is it"` -> `None`
pub fn strip_wake_phrase(transcript: &str, configured_wake_words: &[String]) -> Option<String> {
    let trimmed = clean_lead_punct(transcript.trim());
    if trimmed.is_empty() {
        return None;
    }

    // Build normalized word boundaries mapping back to byte offsets in `trimmed`
    let mut words: Vec<(String, usize, usize)> = Vec::new();
    let mut in_word = false;
    let mut start = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_alphanumeric() {
            if !in_word {
                start = idx;
                in_word = true;
            }
        } else if in_word {
            words.push((trimmed[start..idx].to_lowercase(), start, idx));
            in_word = false;
        }
    }
    if in_word {
        words.push((trimmed[start..].to_lowercase(), start, trimmed.len()));
    }
    if words.is_empty() {
        return None;
    }

    let mut candidates: Vec<Vec<String>> = configured_wake_words
        .iter()
        .map(|w| {
            w.split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .collect();

    for alias in DEFAULT_WAKE_ALIASES {
        let toks: Vec<String> = alias.split_whitespace().map(str::to_string).collect();
        if !candidates.contains(&toks) {
            candidates.push(toks);
        }
    }
    // Check longer phrases first ("hey helix" before bare "helix")
    candidates.sort_by_key(|c| std::cmp::Reverse(c.len()));

    for phrase in candidates {
        if words.len() < phrase.len() {
            continue;
        }
        // Only trigger on bare 1-word "helix" if it is followed by punctuation or is the full phrase
        if phrase.len() == 1 && words.len() > 1 {
            let after_byte = words[0].2;
            let next_char = trimmed[after_byte..].chars().next().unwrap_or(' ');
            if !matches!(next_char, ',' | ':' | '.' | '?' | '!') {
                continue;
            }
        }
        let matched = phrase.iter().enumerate().all(|(i, tok)| words[i].0 == *tok);
        if matched {
            let end_byte = words[phrase.len() - 1].2;
            let rest = trimmed[end_byte..]
                .trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | ':' | '.' | '!' | '?')
                })
                .trim();
            return Some(rest.to_string());
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct WakeLoopOptions {
    pub session_id: String,
    pub mic_selector: Option<String>,
    pub speech_threshold_db: f32,
}

/// Run the always-listening "Hey Helix" hands-free voice loop until `cancel` is set (Ctrl+C).
pub async fn run_hands_free_wake_loop(
    session: &VoiceSession,
    opts: WakeLoopOptions,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let (_, mic_name) = select_input_device(opts.mic_selector.as_deref())?;
    let cfg = &session.runtime().config;
    let remote_token = std::env::var("HELIX_REMOTE_TOKEN").unwrap_or_default();
    let models_url = cfg.voice.models_url.clone();
    let core_url = cfg.node.core_url.clone();
    let node_name = if cfg.node.name.is_empty() {
        cfg.node.role.clone()
    } else {
        cfg.node.name.clone()
    };
    let end_ms = cfg.voice.end_of_speech_ms;
    let follow_up_s = cfg.voice.follow_up_window_s.clamp(3.0, 20.0);
    let wake_words = cfg.assistant.wake_words.clone();

    println!("Helix hands-free wake active.");
    println!("  Microphone : {mic_name}");
    println!(
        "  Wake phrase: Hey Helix (threshold {:.0} dB)",
        opts.speech_threshold_db
    );
    println!("  Press Ctrl+C to stop.\n");

    let mut follow_up_open = false;

    while !cancel.load(Ordering::SeqCst) {
        // Strict speaker gating: never listen while Helix is still talking or working.
        if !session.can_listen() {
            tokio::time::sleep(Duration::from_millis(80)).await;
            continue;
        }
        // Small acoustic tail guard after playback finishes.
        tokio::time::sleep(Duration::from_millis(180)).await;

        let mic_sel = opts.mic_selector.clone();
        let cancel_c = cancel.clone();
        let thresh = opts.speech_threshold_db;
        let start_timeout = if follow_up_open {
            Duration::from_secs_f32(follow_up_s)
        } else {
            Duration::from_secs(60)
        };
        let max_dur = Duration::from_secs(18);

        let captured = tokio::task::spawn_blocking(move || {
            record_utterance_from(
                mic_sel.as_deref(),
                start_timeout,
                end_ms,
                max_dur,
                thresh,
                cancel_c,
            )
        })
        .await;

        let utt = match captured {
            Ok(Ok(Some(u))) => u,
            Ok(Ok(None)) => {
                follow_up_open = false;
                continue;
            }
            Ok(Err(e)) => {
                eprintln!("[voice mic error] {e}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            Err(_) => break,
        };

        let transcript = match transcribe_utterance(
            &utt.samples_16k,
            &models_url,
            &core_url,
            &remote_token,
            None,
        )
        .await
        {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("[voice stt error] {e}");
                continue;
            }
        };

        let command_text = if follow_up_open {
            transcript
        } else if let Some(rest) = strip_wake_phrase(&transcript, &wake_words) {
            // Same-room arbitration when running as a Body alongside Mac mini Core
            let won = arbitrate_wake(&core_url, &remote_token, &node_name, utt.peak_rms_db).await;
            if !won {
                println!("[wake] yielded to closer device");
                continue;
            }
            if !rest.is_empty() {
                rest
            } else {
                // Two-step wake: user said "Hey Helix" and paused for the prompt
                println!("[wake] listening...");
                session.speak_now("Yeah?");
                while !session.can_listen() && !cancel.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
                tokio::time::sleep(Duration::from_millis(160)).await;
                let mic_sel2 = opts.mic_selector.clone();
                let cancel_c2 = cancel.clone();
                let follow = tokio::task::spawn_blocking(move || {
                    record_utterance_from(
                        mic_sel2.as_deref(),
                        Duration::from_secs(7),
                        end_ms,
                        Duration::from_secs(20),
                        thresh,
                        cancel_c2,
                    )
                })
                .await;
                let Ok(Ok(Some(cmd_utt))) = follow else {
                    continue;
                };
                match transcribe_utterance(
                    &cmd_utt.samples_16k,
                    &models_url,
                    &core_url,
                    &remote_token,
                    None,
                )
                .await
                {
                    Ok(Some(t)) => t,
                    _ => continue,
                }
            }
        } else {
            // Ambient speech without wake word: ignore silently.
            continue;
        };

        println!("you> {command_text}");
        let out = session
            .handle_utterance(&opts.session_id, &command_text)
            .await;
        println!("helix> {}", out.reply);
        if !out.pending_spoken.is_empty() {
            println!("[confirm] {}", out.pending_spoken);
        }
        println!("({:.2}s)\n", out.duration_s);

        // Keep mic open for direct reply if Helix asked a question or awaits confirmation.
        follow_up_open = out.expects_reply || !out.pending_action.is_empty();
        if follow_up_open {
            println!("[mic open for follow-up]");
        }
    }

    session.interrupt();
    Ok(())
}
