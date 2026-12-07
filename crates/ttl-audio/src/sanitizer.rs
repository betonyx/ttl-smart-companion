//! Offline TTS text sanitizer (SRS Section 5.3):
//! - Strips URLs (`http://`, `https://`, `www.`)
//! - Collapses repeated characters (e.g. `hellooooooo` -> `helloo`)
//! - Strips excessive emoji (retaining at most 2)
//! - Caps utterances strictly at `240` characters.

use std::sync::OnceLock;

use regex::Regex;

/// Maximum characters allowed per sanitized TTS utterance (SRS Section 5.3).
pub const MAX_TTS_CHARS: usize = 240;
/// Maximum duration in seconds allowed per synthesized TTS utterance (SRS Section 5.3).
pub const MAX_TTS_DURATION_SECS: f32 = 15.0;
/// Maximum consecutive identical characters kept during sanitization.
const MAX_CHAR_REPEAT: usize = 2;
/// Maximum emoji/pictographs kept per utterance.
const MAX_EMOJI_COUNT: usize = 2;

fn url_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:https?://|www\.)\S+").ok())
        .as_ref()
}

fn is_emoji_or_pictograph(c: char) -> bool {
    let cp = u32::from(c);
    (0x1F300..=0x1FAFF).contains(&cp)
        || (0x2600..=0x27BF).contains(&cp)
        || (0xFE00..=0xFE0F).contains(&cp)
        || cp == 0x200D
}

/// Sanitizes raw chat or template text before offline Piper TTS synthesis.
///
/// Returns an empty string if nothing speakable remains after stripping URLs,
/// repeated characters, and excessive emoji.
#[must_use]
pub fn sanitize_tts_text(raw: &str) -> String {
    // 1. Strip URLs.
    let without_urls = match url_regex() {
        Some(re) => re.replace_all(raw, " "),
        None => std::borrow::Cow::Borrowed(raw),
    };

    // 2. Collapse repeated characters and strip excessive emoji.
    let mut cleaned = String::with_capacity(without_urls.len().min(MAX_TTS_CHARS * 4));
    let mut prev_char: Option<char> = None;
    let mut repeat_count: usize = 0;
    let mut emoji_count: usize = 0;

    for ch in without_urls.chars() {
        if ch.is_control() && !ch.is_whitespace() {
            continue;
        }

        if is_emoji_or_pictograph(ch) {
            // Variation selectors / ZWJ don't count as standalone emoji but are dropped once capped.
            let cp = u32::from(ch);
            let is_modifier = (0xFE00..=0xFE0F).contains(&cp) || cp == 0x200D;
            if is_modifier {
                if emoji_count <= MAX_EMOJI_COUNT && emoji_count > 0 {
                    cleaned.push(ch);
                }
                continue;
            }
            emoji_count += 1;
            if emoji_count > MAX_EMOJI_COUNT {
                continue;
            }
            prev_char = Some(ch);
            repeat_count = 1;
            cleaned.push(ch);
            continue;
        }

        let normalized = if ch.is_whitespace() { ' ' } else { ch };
        if Some(normalized) == prev_char {
            repeat_count += 1;
            if normalized == ' ' || repeat_count > MAX_CHAR_REPEAT {
                continue;
            }
        } else {
            prev_char = Some(normalized);
            repeat_count = 1;
        }

        cleaned.push(normalized);
    }

    let trimmed = cleaned.trim();

    // 3. Cap at MAX_TTS_CHARS Unicode scalar values.
    trimmed.chars().take(MAX_TTS_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizer_strips_urls_repeats_excessive_emoji_and_caps_240_chars() {
        let input = "Helloooooo https://example.com/spam www.test.org 🔥🔥🔥🔥🔥 world!!!!!";
        let out = sanitize_tts_text(input);
        assert!(!out.contains("http"));
        assert!(!out.contains("www."));
        assert!(out.contains("Helloo"));
        assert!(!out.contains("Hellooo"));
        assert!(out.contains("world!!"));
        assert!(!out.contains("world!!!"));
        assert_eq!(out.chars().filter(|&c| c == '🔥').count(), 2);

        let long_input = "a b ".repeat(120);
        let capped = sanitize_tts_text(&long_input);
        assert!(capped.chars().count() <= MAX_TTS_CHARS);
    }

    #[test]
    fn sanitizer_returns_empty_for_url_only_input() {
        assert!(sanitize_tts_text("https://tiktok.com/@creator").is_empty());
    }
}
