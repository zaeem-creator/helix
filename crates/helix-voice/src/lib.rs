//! Native Rust voice engine for Helix: `cpal` capture, VAD, streaming `SpeechQueue`,
//! speaker-gated listening, open-mic follow-ups, and same-room wake arbitration.

pub mod audio;
pub mod stt;
pub mod tts;
pub mod wake;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use helix_core::backends::TurnEvent;
use helix_core::runtime::{TurnOutcome, TurnRuntime};

use crate::tts::{SpeechQueue, TtsConfig};

/// Speaker-gated conversational voice turn runner.
/// Streams `speech_chunk` events directly to `SpeechQueue` while Gemini generates.
pub struct VoiceSession {
    runtime: Arc<TurnRuntime>,
    speaker: SpeechQueue,
    working: Arc<AtomicBool>,
}

impl VoiceSession {
    pub fn new(runtime: Arc<TurnRuntime>) -> Self {
        let tts_cfg = TtsConfig {
            models_url: runtime.config.voice.models_url.clone(),
            core_url: runtime.config.node.core_url.clone(),
            remote_token: std::env::var("HELIX_REMOTE_TOKEN").unwrap_or_default(),
            voice: runtime.config.voice.tts_voice.clone(),
            speed: runtime.config.voice.tts_speed,
        };
        Self {
            runtime,
            speaker: SpeechQueue::spawn_with_config(tts_cfg),
            working: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn runtime(&self) -> &Arc<TurnRuntime> {
        &self.runtime
    }

    /// Speak a short system cue (such as wake acknowledgement) directly through `SpeechQueue`.
    pub fn speak_now(&self, text: impl Into<String>) {
        self.speaker.enqueue(text);
    }

    /// Wake word and mic capture MUST be deaf while Helix is speaking or working.
    pub fn can_listen(&self) -> bool {
        !self.speaker.is_speaking() && !self.working.load(Ordering::SeqCst)
    }

    /// Immediately cut speech playback (barge-in / Esc / STOP).
    pub fn interrupt(&self) {
        self.speaker.interrupt();
    }

    /// Run one voice turn with real-time clause-level speech streaming.
    pub async fn handle_utterance(&self, session_id: &str, text: &str) -> TurnOutcome {
        self.working.store(true, Ordering::SeqCst);
        let sp = self.speaker.clone();
        let sink = Arc::new(move |evt: TurnEvent| {
            if evt.kind == "speech_chunk"
                && let Some(line) = evt.data.get("text").and_then(|v| v.as_str())
            {
                sp.enqueue(line.to_string());
            }
        });
        let outcome = self
            .runtime
            .ask(session_id, text, "voice", "", Some(sink))
            .await;
        self.working.store(false, Ordering::SeqCst);
        outcome
    }
}

#[cfg(test)]
mod tests {
    use crate::audio::{TARGET_SAMPLE_RATE, encode_wav_pcm16, rms_db, to_16k_mono};
    use crate::stt::clean_transcript;

    #[test]
    fn audio_resampling_rms_and_wav_header_are_valid() {
        let silence = vec![0.0f32; 480];
        assert!(rms_db(&silence) <= -89.0);

        let loud = vec![0.5f32; 480];
        assert!(rms_db(&loud) > -10.0);

        // 48 kHz stereo (960 samples = 480 stereo frames = 10ms) -> 16 kHz mono (160 samples)
        let stereo_48k = vec![0.25f32; 960];
        let mono_16k = to_16k_mono(&stereo_48k, 2, 48_000);
        assert_eq!(mono_16k.len(), 160);

        let wav = encode_wav_pcm16(&mono_16k, TARGET_SAMPLE_RATE);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + mono_16k.len() * 2);
    }

    #[test]
    fn transcript_filter_drops_hallucinations() {
        assert_eq!(clean_transcript("  Thanks for watching  "), None);
        assert_eq!(clean_transcript("..."), None);
        assert_eq!(
            clean_transcript("  What version is Atrium on?  "),
            Some("What version is Atrium on?".to_string())
        );
        let pcm = crate::stt::encode_pcm16_le(&[0.0, 1.0, -1.0]);
        assert_eq!(pcm.len(), 6);
    }

    #[test]
    fn wake_phrase_detector_matches_one_breath_and_two_step_wakes() {
        use crate::wake::strip_wake_phrase;
        let words = vec!["hey helix".to_string()];
        assert_eq!(
            strip_wake_phrase("Hey Helix, check my printers", &words),
            Some("check my printers".to_string())
        );
        assert_eq!(
            strip_wake_phrase("Hey, Helix!", &words),
            Some(String::new())
        );
        assert_eq!(
            strip_wake_phrase("Okay Felix what time is it", &words),
            None
        );
        assert_eq!(
            strip_wake_phrase("Hey Felix, open Notepad", &words),
            Some("open Notepad".to_string())
        );
        assert_eq!(
            strip_wake_phrase("Helix, summarize Atrium open items", &words),
            Some("summarize Atrium open items".to_string())
        );
        // Plain mention mid-sentence should not false-trigger
        assert_eq!(
            strip_wake_phrase("We are building a helix antenna today", &words),
            None
        );
    }
}
