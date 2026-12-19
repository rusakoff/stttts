use regex::Regex;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

static LINKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!?\[([^\]]+)\]\([^)]*\)").unwrap());
static URLS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s),;!?]+[^\s.,);!?]").unwrap());
static MARKERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[\t ]{0,3}(?:[#>*-]+|\d+\.)[\t ]+").unwrap());
pub fn spoken_text(markdown: &str) -> String {
    let mut spoken = String::new();
    for (index, part) in markdown.split("```").enumerate() {
        if index % 2 != 0 {
            spoken.push_str(" Фрагмент кода в чате. ");
            continue;
        }
        let links = LINKS.replace_all(part, "$1");
        let urls = URLS.replace_all(&links, "ссылка");
        spoken.extend(
            MARKERS
                .replace_all(&urls, "")
                .chars()
                .filter(|c| !matches!(c, '*' | '_' | '`' | '~' | '|')),
        );
    }
    if !spoken.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    spoken.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Prefer a sentence or clause boundary when a passage exceeds the model limit.
/// Return a byte offset so Cyrillic and combining marks stay intact.
pub fn speech_chunk_end(text: &str, limit: usize) -> usize {
    let Some((cut, _)) = text.char_indices().nth(limit) else {
        return text.len();
    };
    let prefix = &text[..cut];
    let minimum = limit / 2;
    let mut sentence = None;
    let mut clause = None;
    let mut space = None;
    for (count, (index, ch)) in prefix.char_indices().enumerate() {
        if ch.is_whitespace() {
            space = Some(index);
            if count >= minimum {
                let before = prefix[..index].trim_end_matches(['"', '»', '”', ')']);
                if before.ends_with(['.', '!', '?', '…']) {
                    sentence = Some(index);
                } else if before.ends_with([',', ';', ':', '—']) {
                    clause = Some(index);
                }
            }
        }
    }
    sentence
        .or(clause)
        .or(space.filter(|&i| i > 0))
        .unwrap_or_else(|| {
            text.grapheme_indices(true)
                .map(|(index, _)| index)
                .take_while(|&index| index <= cut)
                .last()
                .filter(|&index| index > 0)
                .unwrap_or_else(|| text.graphemes(true).next().unwrap().len())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_speech_prefers_sentence_and_clause_boundaries() {
        let sentence = format!("{}конец. ", "слово ".repeat(36));
        let text = format!("{}{}", sentence, "продолжение ".repeat(20));
        let end = speech_chunk_end(&text, 360);
        assert_eq!(text[..end].trim(), sentence.trim());

        let clause = format!("{}однако, ", "слово ".repeat(35));
        let text = format!("{}{}", clause, "продолжение ".repeat(20));
        let end = speech_chunk_end(&text, 360);
        assert_eq!(text[..end].trim(), clause.trim());
    }

    #[test]
    fn long_unbroken_words_do_not_split_combining_accents() {
        let text = format!("{}а\u{301}б", "а".repeat(359));
        let end = speech_chunk_end(&text, 360);
        assert!(!text[end..].starts_with('\u{301}'));
        assert_eq!(format!("{}{}", &text[..end], &text[end..]), text);
    }

    #[test]
    fn speech_skips_code_blocks_and_keeps_link_labels() {
        assert_eq!(
            spoken_text(
                "# Ответ. [Сайт](https://example.com)

```rust
let a = 1;
```

Дальше."
            ),
            "Ответ. Сайт Фрагмент кода в чате. Дальше."
        );
    }
}
