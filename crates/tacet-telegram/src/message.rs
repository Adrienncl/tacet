//! Plain-text message splitting for Telegram's length limit.

/// Telegram's maximum text message length, counted in UTF-16 code units.
pub const MAX_TELEGRAM_MESSAGE_UTF16_UNITS: usize = 4096;

/// Splits text into ordered chunks of at most `limit_utf16_units` UTF-16 code units.
///
/// Splits always happen on Unicode scalar boundaries (never inside a surrogate pair),
/// without dropping any character. When a split is needed, the chunk prefers the last
/// newline or space that fits inside the limit.
pub fn split_message(text: &str, limit_utf16_units: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let limit = limit_utf16_units.max(1);
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut units_used = 0usize;
        let mut hard_end = rest.len();
        let mut soft_end = None;
        for (index, ch) in rest.char_indices() {
            let units = ch.len_utf16();
            if units_used.saturating_add(units) > limit && index > 0 {
                hard_end = index;
                break;
            }
            units_used = units_used.saturating_add(units);
            if ch == '\n' || ch == ' ' {
                soft_end = Some(index + ch.len_utf8());
            }
        }
        let end = if hard_end < rest.len() {
            soft_end.unwrap_or(hard_end)
        } else {
            rest.len()
        };
        let (chunk, tail) = rest.split_at(end);
        chunks.push(chunk.to_string());
        rest = tail;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16_units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    #[test]
    fn split_message_handles_empty_short_exact_and_unicode_text() {
        assert!(split_message("", 4096).is_empty());
        assert_eq!(split_message("hello", 4096), vec!["hello".to_string()]);
        let exact = "a".repeat(10);
        assert_eq!(split_message(&exact, 10), vec![exact]);
        let unicode = "é".repeat(25);
        let chunks = split_message(&unicode, 10);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|chunk| utf16_units(chunk) <= 10));
        assert_eq!(chunks.concat(), unicode);
    }

    #[test]
    fn split_message_prefers_whitespace_without_dropping_characters() {
        let text = format!("{} {} tail", "A".repeat(50), "B".repeat(50));
        let chunks = split_message(&text, 60);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks.concat(), text);
        for chunk in &chunks {
            assert!(utf16_units(chunk) <= 60);
        }
        let lines = "line one\nline two\nline three";
        let chunks = split_message(lines, 12);
        assert_eq!(chunks.concat(), lines);
        assert!(chunks.iter().all(|chunk| utf16_units(chunk) <= 12));
    }

    #[test]
    fn split_message_counts_utf16_units_for_emoji_without_breaking_chars() {
        let emoji = "😀";
        assert_eq!(emoji.encode_utf16().count(), 2);
        let text = emoji.repeat(5);
        let chunks = split_message(&text, 4);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|chunk| utf16_units(chunk) <= 4));
        assert_eq!(chunks.concat(), text);

        let telegram_limit = emoji.repeat(4096);
        assert_eq!(utf16_units(&telegram_limit), 8192);
        let chunks = split_message(&telegram_limit, MAX_TELEGRAM_MESSAGE_UTF16_UNITS);
        assert_eq!(chunks.len(), 2);
        assert!(chunks
            .iter()
            .all(|chunk| utf16_units(chunk) <= MAX_TELEGRAM_MESSAGE_UTF16_UNITS));
        assert_eq!(chunks.concat(), telegram_limit);
        assert!(chunks
            .iter()
            .all(|chunk| chunk.chars().all(|ch| ch == '😀')));
    }
}
