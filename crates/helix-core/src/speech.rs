//! Conversational speech formatting, clause-level streaming chunker, and reply cues.

use std::sync::OnceLock;

use regex::Regex;

fn code_block_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)```.*?```").expect("valid"))
}

fn inline_code_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"`([^`]+)`").expect("valid"))
}

fn md_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").expect("valid"))
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"https?://(?:www\.)?([^\s/]+)[^\s]*").expect("valid"))
}

fn heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s{0,3}#{1,6}\s+").expect("valid"))
}

fn bullet_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*[-*•]\s+").expect("valid"))
}

fn table_sep_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*\|?[\s:-]+\|[\s|:-]*$").expect("valid"))
}

fn emphasis_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\*\*|__|\*|_)").expect("valid"))
}

fn clause_end_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[.!?]+(?:\s+|$)").expect("valid"))
}

fn abbrev_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:Mr|Mrs|Ms|Dr|Prof|Jr|Sr|St|vs|etc|e\.g|i\.e|v\d+)\.$").expect("valid")
    })
}

fn ends_question_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\?['")\]]*\s*$"#).expect("valid"))
}

fn invites_reply_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(let me know|tell me|say the word|just say|your call|want me to|should i|which one|sound good|ready for that)\b")
            .expect("valid")
    })
}

/// Convert markdown/screen text into natural spoken English.
pub fn clean_for_speech(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let s = code_block_re().replace_all(text, " (code shown on screen) ");
    let s = table_sep_re().replace_all(&s, "");
    let s = md_link_re().replace_all(&s, "$1");
    let s = url_re().replace_all(&s, "$1");
    let s = heading_re().replace_all(&s, "");
    let s = bullet_re().replace_all(&s, "");
    let s = inline_code_re().replace_all(&s, "$1");
    let s = emphasis_re().replace_all(&s, "");
    let s = s.replace('|', ", ");
    let s = s.replace('\u{2014}', ", ").replace('\u{2013}', " to ");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for m in clause_end_re().find_iter(text) {
        let piece = text[start..m.end()].trim();
        if !piece.is_empty() {
            out.push(piece.to_string());
        }
        start = m.end();
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// Keep spoken answers concise while preserving the full reply on screen.
pub fn spoken_digest(text: &str, max_words: usize) -> String {
    let cleaned = clean_for_speech(text);
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.len() <= max_words {
        return cleaned;
    }
    let sentences = split_sentences(&cleaned);
    let mut kept = Vec::new();
    let mut count = 0usize;
    for sent in sentences {
        let sw = sent.split_whitespace().count();
        if !kept.is_empty() && count + sw > max_words {
            break;
        }
        kept.push(sent);
        count += sw;
    }
    if kept.is_empty() {
        format!(
            "{}. Full details are on screen.",
            words[..max_words].join(" ")
        )
    } else {
        format!("{} Full details are on screen.", kept.join(" "))
    }
}

/// Format a reply as clean, scannable plain text for iMessage.
pub fn format_for_imessage(text: &str, max_chars: usize) -> String {
    let s = code_block_re().replace_all(text, "[code block omitted - open Helix web app]");
    let s = md_link_re().replace_all(&s, "$1");
    let s = heading_re().replace_all(&s, "");
    let s = inline_code_re().replace_all(&s, "$1");
    let s = emphasis_re().replace_all(&s, "");
    let s = s.replace('\u{2014}', " - ").replace('\u{2013}', "-");
    let out = s
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    if out.len() > max_chars {
        let slice = &out[..out.floor_char_boundary(max_chars)];
        let cut = slice.rfind(' ').unwrap_or(slice.len());
        format!("{}... (full reply in Helix web app)", &slice[..cut])
    } else {
        out
    }
}

/// True if Helix's final sentence invites a direct spoken response (keeps mic open).
pub fn expects_reply(text: &str) -> bool {
    let sentences = split_sentences(text.trim());
    let Some(tail) = sentences.last() else {
        return false;
    };
    ends_question_re().is_match(tail) || invites_reply_re().is_match(tail)
}

/// Incrementally extracts complete speakable sentences from streaming LLM deltas.
pub struct SpeechChunker {
    min_chars: usize,
    max_words_total: usize,
    buf: String,
    emitted_words: usize,
    in_code_block: bool,
    capped: bool,
}

impl Default for SpeechChunker {
    fn default() -> Self {
        Self::new(24, 85)
    }
}

impl SpeechChunker {
    pub fn new(min_chars: usize, max_words_total: usize) -> Self {
        Self {
            min_chars,
            max_words_total,
            buf: String::new(),
            emitted_words: 0,
            in_code_block: false,
            capped: false,
        }
    }

    pub fn feed(&mut self, delta: &str) -> Vec<String> {
        if delta.is_empty() || self.capped {
            return Vec::new();
        }
        self.buf.push_str(delta);

        if self.buf.contains("```") {
            let parts: Vec<&str> = self.buf.split("```").collect();
            if parts.len().is_multiple_of(2) {
                self.in_code_block = !self.in_code_block;
            }
            self.buf = if self.in_code_block {
                String::new()
            } else {
                parts.last().copied().unwrap_or_default().to_string()
            };
            if self.in_code_block {
                return Vec::new();
            }
        }
        if self.in_code_block {
            return Vec::new();
        }

        let mut ready = Vec::new();
        while let Some(m) = clause_end_re().find(&self.buf) {
            let mut end = m.end();
            let candidate = self.buf[..end].trim();
            if candidate.len() < self.min_chars && !candidate.contains('\n') {
                break;
            }
            if abbrev_re().is_match(candidate) {
                let Some(next_m) = clause_end_re().find(&self.buf[end..]) else {
                    break;
                };
                end += next_m.end();
            }
            let chunk_raw = self.buf[..end].trim().to_string();
            self.buf = self.buf[end..].trim_start().to_string();
            let cleaned = clean_for_speech(&chunk_raw);
            if !cleaned.is_empty() {
                ready.extend(self.accept(cleaned));
                if self.capped {
                    break;
                }
            }
        }
        ready
    }

    pub fn flush(&mut self) -> Vec<String> {
        if self.capped || self.in_code_block {
            self.buf.clear();
            return Vec::new();
        }
        let cleaned = clean_for_speech(&self.buf);
        self.buf.clear();
        if cleaned.is_empty() {
            Vec::new()
        } else {
            self.accept(cleaned)
        }
    }

    fn accept(&mut self, sentence: String) -> Vec<String> {
        let words = sentence.split_whitespace().count();
        if self.emitted_words + words > self.max_words_total {
            self.capped = true;
            if self.emitted_words == 0 {
                let short = sentence
                    .split_whitespace()
                    .take(self.max_words_total)
                    .collect::<Vec<_>>()
                    .join(" ");
                self.emitted_words += self.max_words_total;
                return vec![format!("{short}. Full details are on screen.")];
            }
            return vec!["Full details are on screen.".into()];
        }
        self.emitted_words += words;
        vec![sentence]
    }
}
