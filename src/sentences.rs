use regex::Regex;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

static LINKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!?\[([^\]]+)\]\([^)]*\)").unwrap());
static URLS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s),;!?]+[^\s.,);!?]").unwrap());
static MARKERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[\t ]{0,3}(?:[#>*-]+|\d+\.)[\t ]+").unwrap());
static NON_LATIN_LETTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Letter}&&\P{Latin}]").unwrap());
static FIRST_PAUSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:[!?]+|[.,;:—])[»”"]?(?:\s+|$)"#).unwrap());

static RUSSIAN_STRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)([аеёиоуыэюя])\x{301}+").unwrap());

#[derive(Clone, Copy, Default)]
pub struct SpeechHints {
    pub stress: bool,
    pub focus: bool,
}

impl SpeechHints {
    // The opening delimiter can arrive a few tokens before its closing pair.
    // Hide it immediately, but retain the raw stream for speech and replay.
    pub fn chat_text(self, text: &str) -> Cow<'_, str> {
        let plain = if self.stress && text.contains('\u{301}') {
            RUSSIAN_STRESS.replace_all(text, "$1")
        } else {
            Cow::Borrowed(text)
        };
        if self.focus && plain.contains(['‹', '›']) {
            Cow::Owned(plain.replace(['‹', '›'], ""))
        } else {
            plain
        }
    }
}

fn first_phrase_end(text: &str, allow_clause: bool) -> Option<usize> {
    for boundary in FIRST_PAUSE.find_iter(text) {
        let prefix = text[..boundary.start()].trim();
        // Let the sentence splitter and markup cleanup handle rich text as a unit.
        if prefix.contains(['[', ']', '(', ')', '`', '<', '>']) || prefix.contains("://") {
            return None;
        }
        let pause = boundary.as_str();
        let has_separator = pause.ends_with(char::is_whitespace);
        let last = prefix.split_whitespace().last().unwrap_or("");
        let complete = match pause.as_bytes()[0] {
            b'!' | b'?' => last.chars().any(char::is_alphanumeric),
            b'.' => {
                let last = SpeechHints {
                    stress: true,
                    focus: true,
                }
                .chat_text(last);
                has_separator
                    && last.chars().count() >= 4
                    && last.chars().all(char::is_alphabetic)
                    && !matches!(last.to_lowercase().as_str(), "напр" | "сокр")
            }
            _ => {
                allow_clause
                    && has_separator
                    && !last.ends_with(|c: char| c.is_ascii_digit())
                    && prefix.chars().count() >= 26
                    && prefix.split_whitespace().count() >= 5
            }
        };
        if complete {
            return Some(boundary.end());
        }
    }
    None
}

pub fn is_english_text(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_alphabetic()) && !NON_LATIN_LETTER.is_match(text)
}

pub const PASSAGE_CHAR_LIMIT: usize = 190;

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

/// Keep prosody across sentence boundaries. Never
/// split a complete sentence to fit the smaller multi-sentence budget.
pub fn take_passage(
    queue: &mut VecDeque<String>,
    english_ready: bool,
    wait_for_context: bool,
) -> Option<String> {
    let first = queue.front()?;
    if english_ready && is_english_text(first) {
        return queue.pop_front();
    }
    let mut length = first.chars().count();
    let mut count = 1;
    for next in queue.iter().skip(1) {
        let combined = length + 1 + next.chars().count();
        if combined > PASSAGE_CHAR_LIMIT || (english_ready && is_english_text(next)) {
            break;
        }
        length = combined;
        count += 1;
    }
    // Only a brief lead-in ("Да.", "Конечно!") needs extra context.
    // A longer opener already provides enough speech to queue the next one.
    if wait_for_context && queue.len() == 1 && length < 16 {
        return None;
    }
    Some(queue.drain(..count).collect::<Vec<_>>().join(" "))
}

pub fn take_with_followup(
    queue: &mut VecDeque<String>,
    english_ready: bool,
    closed: bool,
) -> Option<String> {
    let first = queue.front()?;
    let length = first.chars().count();
    if length >= 16 || (english_ready && is_english_text(first)) {
        return queue.pop_front();
    }
    // A very short prompt can make the model continue past the final word.
    // Give it one complete follow-up sentence when it belongs to this voice.
    let Some(next) = queue.get(1) else {
        return if closed { queue.pop_front() } else { None };
    };
    if length + 1 + next.chars().count() > 360 || (english_ready && is_english_text(next)) {
        return queue.pop_front();
    }
    Some(queue.drain(..2).collect::<Vec<_>>().join(" "))
}

#[derive(Default)]
pub struct Sentences {
    pending: String,
    fence_tail: String,
    in_fence: bool,
    start_early: bool,
    allow_clause: bool,
}

impl Sentences {
    pub fn live() -> Self {
        Self {
            start_early: true,
            allow_clause: true,
            ..Self::default()
        }
    }

    /// Start on complete opening sentences without waiting for a second
    /// sentence. Keep clauses together so the voice hears the question mark.
    pub fn conversational() -> Self {
        Self {
            start_early: true,
            ..Self::default()
        }
    }

    pub fn push(&mut self, delta: &str, final_delta: bool) -> Vec<String> {
        let mut input = std::mem::take(&mut self.fence_tail);
        input.push_str(delta);
        let mut parts = input.split("```").peekable();
        let mut first = true;
        while let Some(mut part) = parts.next() {
            if !first {
                self.in_fence = !self.in_fence;
                if self.in_fence {
                    let preceding = self.pending.split_sentence_bounds().last().unwrap_or("");
                    let code_notice = if is_english_text(preceding) {
                        " Code snippet in the chat. "
                    } else {
                        " Фрагмент кода в чате. "
                    };
                    self.pending.push_str(code_notice);
                }
            }
            first = false;
            if parts.peek().is_none() && !final_delta {
                if part.ends_with("``") {
                    self.fence_tail.push_str("``");
                } else if part.ends_with('`') {
                    self.fence_tail.push('`');
                }
                part = &part[..part.len() - self.fence_tail.len()];
            }
            if !self.in_fence {
                self.pending.push_str(part);
            }
        }
        let mut parts = self.pending.split_sentence_bounds().collect::<Vec<_>>();
        let remainder = if final_delta {
            ""
        } else {
            let tail = parts.pop().unwrap_or("");
            if self.start_early && parts.is_empty() {
                if let Some(end) = first_phrase_end(tail, self.allow_clause) {
                    let (phrase, rest) = tail.split_at(end);
                    parts.push(phrase);
                    rest
                } else {
                    tail
                }
            } else {
                tail
            }
        }
        .to_owned();
        let mut output = Vec::new();
        for part in parts {
            let links = LINKS.replace_all(part, "$1");
            let link_label = if is_english_text(&URLS.replace_all(&links, "")) {
                "link"
            } else {
                "ссылка"
            };
            let urls = URLS.replace_all(&links, link_label);
            let plain: String = MARKERS
                .replace_all(&urls, "")
                .chars()
                .filter(|c| !matches!(c, '*' | '_' | '`' | '~' | '|'))
                .collect();
            let normalized = plain.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut remaining = normalized.as_str();
            while !remaining.is_empty() {
                let end = speech_chunk_end(remaining, 360);
                let chunk = remaining[..end].trim();
                if chunk.chars().any(char::is_alphanumeric) {
                    output.push(chunk.to_owned());
                }
                remaining = remaining[end..].trim_start();
            }
        }
        self.pending = remainder;
        if !output.is_empty() {
            self.start_early = false;
        }
        output
    }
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
        let chunks = Sentences::default().push(&text, true);
        assert_eq!(chunks[0], clause.trim());
        assert_eq!(chunks.join(" "), text.trim());
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 360));
    }

    #[test]
    fn long_unbroken_words_do_not_split_combining_accents() {
        let text = format!("{}а\u{301}б", "а".repeat(359));
        let end = speech_chunk_end(&text, 360);
        assert!(!text[end..].starts_with('\u{301}'));
        assert_eq!(format!("{}{}", &text[..end], &text[end..]), text);
    }

    #[test]
    fn short_sentence_waits_for_one_followup_without_changing_punctuation() {
        let mut sentences = Sentences::default();
        let mut queue: VecDeque<_> = sentences.push("Привет! Всё нормально,", false).into();
        assert_eq!(take_with_followup(&mut queue, true, false), None);
        queue.extend(sentences.push(" на связи. А у тебя как?", true));
        assert_eq!(
            take_with_followup(&mut queue, true, true).as_deref(),
            Some("Привет! Всё нормально, на связи.")
        );
        assert_eq!(
            take_with_followup(&mut queue, true, true).as_deref(),
            Some("А у тебя как?")
        );

        let mut queue = VecDeque::from(["Привет!".into(), "How are you today?".into()]);
        assert_eq!(
            take_with_followup(&mut queue, true, false).as_deref(),
            Some("Привет!")
        );
        assert_eq!(
            take_with_followup(&mut queue, true, false).as_deref(),
            Some("How are you today?")
        );

        let mut queue = VecDeque::from(["Привет!".into()]);
        assert_eq!(
            take_with_followup(&mut queue, true, true).as_deref(),
            Some("Привет!")
        );
    }

    #[test]
    fn stress_keeps_punctuation_and_fast_sentence_boundaries() {
        let mut sentences = Sentences::conversational();
        assert!(sentences.push("Вижу за", false).is_empty());
        assert_eq!(sentences.push("́мок. и", false), ["Вижу за́мок."]);
        assert_eq!(sentences.push(" дверь.", true), ["и дверь."]);
        let marked = "Всё, 2+2, C++, café, А́тлас и бельё.";
        assert_eq!(
            SpeechHints {
                stress: true,
                focus: false
            }
            .chat_text(marked),
            "Всё, 2+2, C++, café, Атлас и бельё."
        );
        assert_eq!(SpeechHints::default().chat_text(marked), marked);
    }

    #[test]
    fn qwen_reads_neighbouring_sentences_together_even_when_streamed() {
        let mut sentences = Sentences::default();
        let mut queue = VecDeque::new();
        queue.extend(sentences.push("Ты слы́шишь? За ок", false));
        assert_eq!(queue.len(), 1);
        assert_eq!(take_passage(&mut queue, true, true), None);
        queue.extend(sentences.push("ном тихо. Пойдём гулять!", true));
        assert_eq!(
            take_passage(&mut queue, true, false).unwrap(),
            "Ты слы́шишь? За окном тихо. Пойдём гулять!"
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn qwen_flushes_on_timeout_or_language_switch() {
        let mut queue = VecDeque::from(["Привет!".to_owned()]);
        assert_eq!(take_passage(&mut queue, true, true), None);
        assert_eq!(take_passage(&mut queue, true, false).unwrap(), "Привет!");
        queue.extend(Sentences::default().push("Раз. Два! Hello there. Три.", true));
        for expected in ["Раз. Два!", "Hello there.", "Три."] {
            let wait = queue.len() > 1;
            assert_eq!(take_passage(&mut queue, true, wait).unwrap(), expected);
        }
        assert!(queue.is_empty());
    }

    #[test]
    fn qwen_does_not_delay_a_full_opener_or_two_ready_sentences() {
        let opening = "Встретимся завтра утром.";
        let mut queue = VecDeque::from([opening.to_owned()]);
        assert_eq!(
            take_passage(&mut queue, true, true).as_deref(),
            Some(opening)
        );
        queue.extend(["Да.".to_owned(), "Пойдём!".to_owned()]);
        assert_eq!(
            take_passage(&mut queue, true, true).as_deref(),
            Some("Да. Пойдём!")
        );
    }

    #[test]
    fn qwen_bounds_lookahead_and_keeps_long_sentences_intact() {
        let long = "Очень ".repeat(36) + "длинная фраза.";
        let opening = "Скоро ".repeat(21) + "утро.";
        let mut queue = VecDeque::from([opening.clone()]);
        assert_eq!(take_passage(&mut queue, true, true), Some(opening));
        queue.extend(["Начало.".to_owned(), long.clone(), "Конец.".to_owned()]);
        assert_eq!(take_passage(&mut queue, true, true).unwrap(), "Начало.");
        assert_eq!(take_passage(&mut queue, true, false), Some(long));
        assert_eq!(take_passage(&mut queue, true, false).unwrap(), "Конец.");
    }

    #[test]
    fn streams_sentences_and_skips_split_code_blocks() {
        let mut sentences = Sentences::default();
        assert!(sentences.push("Первый ответ. `", false).is_empty());
        assert_eq!(
            sentences.push("``rust\nlet a = 1;\n``", false),
            ["Первый ответ."]
        );
        assert_eq!(
            sentences.push("` Последняя фраза.", true),
            ["Фрагмент кода в чате.", "Последняя фраза."]
        );
    }

    #[test]
    fn identifies_english_after_removing_markdown_links() {
        let chunks = Sentences::default().push(
            "Read the [guide](https://example.com/руководство). Проверь API. Try 2 tests!",
            true,
        );
        assert_eq!(chunks, ["Read the guide.", "Проверь API.", "Try 2 tests!"]);
        assert!(is_english_text(&chunks[0]));
        assert!(!is_english_text(&chunks[1]));
        assert!(is_english_text(&chunks[2]));
        assert!(!is_english_text("123"));
        assert_eq!(
            Sentences::default().push("See https://example.com/help!", true),
            ["See link!"],
        );
        let chunks =
            Sentences::default().push("Try this.\n```sh\ncargo test\n```\nThen retry.", true);
        assert_eq!(
            chunks,
            ["Try this.", "Code snippet in the chat.", "Then retry."]
        );
    }

    #[test]
    fn keeps_spoken_numbers_and_explicit_stress_across_deltas() {
        let mut sentences = Sentences::default();
        assert!(sentences.push("Встреча за́втра в 09:", false).is_empty());
        assert_eq!(
            sentences.push("05. Скидка 3,14%. Дата 12.05.", false),
            ["Встреча за́втра в 09:05.", "Скидка 3,14%."],
        );
        assert_eq!(sentences.push("2026.", true), ["Дата 12.05.2026."]);
    }

    #[test]
    fn conversational_opener_keeps_question_intonation() {
        let mut speech = Sentences::conversational();
        assert!(
            speech
                .push("Помнишь тот дом на берегу озера, ", false)
                .is_empty()
        );
        assert_eq!(
            speech.push("где мы встречались?", false),
            ["Помнишь тот дом на берегу озера, где мы встречались?"]
        );
        assert_eq!(speech.push(" Там теперь сад.", true), ["Там теперь сад."]);
    }

    #[test]
    fn live_starts_at_a_pause_without_consuming_the_rest_of_the_sentence() {
        let mut live = Sentences::live();
        let mut chat = Sentences::default();
        let opening = "Мы можем проверить работу микрофона, ";
        assert_eq!(
            live.push(opening, false),
            ["Мы можем проверить работу микрофона,"]
        );
        assert!(chat.push(opening, false).is_empty());

        assert!(live.push("пока не вышли из настроек, ", false).is_empty());
        assert_eq!(
            live.push("и затем сделать запись.", true),
            ["пока не вышли из настроек, и затем сделать запись."]
        );
        assert_eq!(
            chat.push("пока открыто окно.", true),
            ["Мы можем проверить работу микрофона, пока открыто окно."]
        );
    }

    #[test]
    fn live_starts_after_a_complete_opening_without_another_sentence() {
        let mut live = Sentences::live();
        assert_eq!(live.push("Это возможно. ", false), ["Это возможно."]);
        assert!(live.push("", true).is_empty());
        assert_eq!(
            Sentences::live().push("Слышите меня?", false),
            ["Слышите меня?"]
        );
    }

    #[test]
    fn live_keeps_numbers_abbreviations_and_incomplete_links_together() {
        let mut live = Sentences::live();
        assert!(
            live.push("Встреча начинается завтра ровно в 09:", false)
                .is_empty()
        );
        assert_eq!(
            live.push("05. Скидка 3,14%.", true),
            ["Встреча начинается завтра ровно в 09:05.", "Скидка 3,14%."]
        );
        let mut live = Sentences::live();
        assert!(live.push("См. ", false).is_empty());
        assert!(
            live.push("[руководство](https://example.com/", false)
                .is_empty()
        );
        assert_eq!(live.push("help).", true), ["См. руководство."]);
    }
}
