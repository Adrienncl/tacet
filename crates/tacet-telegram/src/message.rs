//! Plain-text message splitting for Telegram's length limit.

/// Telegram's maximum text message length, counted in Unicode scalar values here.
pub const MAX_TELEGRAM_MESSAGE_CHARS: usize = 4096;

/// Splits text into ordered chunks of at most `limit` characters without dropping any character.
///
/// When a split is needed, the chunk prefers the last newline or space inside the limit.
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let limit = limit.max(1);
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut hard_end = rest.len();
        let mut soft_end = None;
        for (count, (index, ch)) in rest.char_indices().enumerate() {
            if count == limit {
                hard_end = index;
                break;
            }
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

    #[test]
    fn split_message_handles_empty_short_exact_and_unicode_text() {
        assert!(split_message("", 4096).is_empty());
        assert_eq!(split_message("hello", 4096), vec!["hello".to_string()]);
        let exact = "a".repeat(10);
        assert_eq!(split_message(&exact, 10), vec![exact]);
        let unicode = "é".repeat(25);
        let chunks = split_message(&unicode, 10);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 10));
        assert_eq!(chunks.concat(), unicode);
    }

    #[test]
    fn split_message_prefers_whitespace_without_dropping_characters() {
        let text = format!("{} {} tail", "A".repeat(50), "B".repeat(50));
        let chunks = split_message(&text, 60);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks.concat(), text);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= 60);
        }
        let lines = "line one\nline two\nline three";
        let chunks = split_message(lines, 12);
        assert_eq!(chunks.concat(), lines);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 12));
    }
}
