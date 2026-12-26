//! The message that a finished question becomes.
//!
//! Every text of an answer is untrusted. It is escaped, and [`plain`] keeps Telegram from making a
//! link of a part of it. The only links are those of this module: the number of a source and the button.

use capture_result::{escape_html, url_button};
use platform_api::{Answer, Passage, QuestionFailure, QuestionState};
use telegram_persistence::outbound_jobs::MessagePayload;
use url::Url;
use uuid::Uuid;

/// What Telegram allows after it parsed the entities, so tags and escapes do not count. UTF-16 units
/// never undercount a character.
const VISIBLE_CAP: usize = 4096;
/// Held back for the lines that count what did not fit.
const TAIL_RESERVE: usize = 64;
/// Invisible, breaks no word in two, and ends every pattern that Telegram makes a link of.
const WORD_JOINER: char = '\u{2060}';

const NOTHING_FOUND: &str = "Your library says nothing about this.";
const WITHDRAWN: &str = "A source of this answer was deleted, and the answer with it.";
const NO_ANSWER: &str = "This question has no answer. Ask it again later.";
/// Platform no longer has the question.
pub(super) const GONE: &str = "This question is no longer there. It was probably deleted.";
/// The end of the question passed and nobody could read it.
pub(super) const UNREAD: &str = "The answer could not be read.";

/// The message of a finished question.
pub(super) fn finished(
    state: &QuestionState,
    question_id: Uuid,
    web: Option<&Url>,
) -> MessagePayload {
    let text = match state {
        QuestionState::Answered(answer) if !answer.statements.is_empty() => {
            answer_text(answer, web)
        }
        QuestionState::NothingFound => NOTHING_FOUND.to_owned(),
        QuestionState::Failed(failure) => failure_text(failure),
        QuestionState::Withdrawn => WITHDRAWN.to_owned(),
        QuestionState::Answered(_) | QuestionState::Waiting | QuestionState::Other => {
            NO_ANSWER.to_owned()
        }
    };
    message(text, question_id, web)
}

/// `text` with the button to the page of the question, where it can be deleted.
pub(super) fn message(text: String, question_id: Uuid, web: Option<&Url>) -> MessagePayload {
    MessagePayload {
        text,
        parse_mode: Some("HTML".to_owned()),
        reply_markup: web.map(|web| url_button(&page(web, "ask", question_id))),
        reply_to_message_id: None,
        no_link_preview: true,
    }
}

fn failure_text(failure: &QuestionFailure) -> String {
    match failure.reason.as_str() {
        "limit_reached" => match failure.retry_at.and_then(utc_minute) {
            Some(room) => {
                format!("The spending limit for AI is used up. Ask again after {room} UTC.")
            }
            None => "The spending limit for AI is used up. Only a higher limit helps.".to_owned(),
        },
        "provider_unavailable" => "The model could not be asked. Ask again later.".to_owned(),
        "invalid_answer" => {
            "The model gave no answer that passed the checks. Ask again, or in other words."
                .to_owned()
        }
        "search_timeout" => "The search took too long. Ask a shorter question.".to_owned(),
        "expired" => "The question waited too long for its turn. Ask it again.".to_owned(),
        _ => NO_ANSWER.to_owned(),
    }
}

/// The first full minute at or after `time`.
fn utc_minute(time: jiff::Timestamp) -> Option<String> {
    let minute = time
        .round(
            jiff::TimestampRound::new()
                .smallest(jiff::Unit::Minute)
                .mode(jiff::RoundMode::Ceil),
        )
        .ok()?;
    Some(minute.strftime("%Y-%m-%d %H:%M").to_string())
}

/// The statements with the numbers of their passages, then the sources by number.
///
/// A statement or a source is shown whole or counted, never cut.
fn answer_text(answer: &Answer, web: Option<&Url>) -> String {
    let mut text = Bounded::default();
    let statements = answer
        .statements
        .iter()
        .enumerate()
        .map(|(place, statement)| {
            let mut line = if place == 0 {
                String::new()
            } else {
                "\n\n".to_owned()
            };
            line.push_str(&plain(&statement.text));
            for number in &statement.passages {
                line.extend([" [", &number.to_string(), "]"]);
            }
            (escape_html(&line), line)
        });
    text.add_all(statements, "statements");

    if !answer.passages.is_empty() {
        text.add("\n\n<b>Sources</b>", "\n\nSources");
        let sources = answer.passages.iter().map(|passage| source(passage, web));
        text.add_all(sources, "sources");
    }
    text.html
}

/// The line of one source as HTML and as it is seen.
fn source(passage: &Passage, web: Option<&Url>) -> (String, String) {
    let number = format!("[{}]", passage.number);
    let rest = format!(" {} \u{00b7} {}", plain(&passage.title), passage.added_on);
    let seen = format!("\n{number}{rest}");
    let number = match web {
        Some(web) => format!(
            "<a href=\"{}\">{number}</a>",
            escape_html(&page(web, "documents", passage.analysis_id))
        ),
        None => number,
    };
    (format!("\n{number}{}", escape_html(&rest)), seen)
}

/// The text of a message and how much of it is seen.
#[derive(Default)]
struct Bounded {
    html: String,
    units: usize,
}

impl Bounded {
    fn add(&mut self, html: &str, seen: &str) {
        self.html.push_str(html);
        self.units += seen.encode_utf16().count();
    }

    /// Add pairs of HTML and visible text while they fit, and count the rest.
    fn add_all(&mut self, parts: impl Iterator<Item = (String, String)>, noun: &str) {
        let mut left = 0_usize;
        for (html, seen) in parts {
            if left == 0 && self.units + seen.encode_utf16().count() + TAIL_RESERVE <= VISIBLE_CAP {
                self.add(&html, &seen);
            } else {
                left += 1;
            }
        }
        if left > 0 {
            let line = format!("\n+{left} more {noun}");
            self.add(&line, &line);
        }
    }
}

/// `text` on one line, with nothing in it that Telegram makes a link of by itself.
///
/// The Bot API has no switch for that. An address, a mention, a hashtag, a cashtag and a command each
/// need one of these characters and the one after it side by side, so a word joiner between the two
/// prevents them all.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !plain.is_empty() {
            plain.push(' ');
        }
        let mut characters = word.chars().peekable();
        while let Some(character) = characters.next() {
            plain.push(character);
            if matches!(character, '.' | '@' | '#' | '$' | '/' | ':') && characters.peek().is_some()
            {
                plain.push(WORD_JOINER);
            }
        }
    }
    plain
}

fn page(web: &Url, kind: &str, id: Uuid) -> String {
    let mut page = web.clone();
    if let Ok(mut path) = page.path_segments_mut() {
        path.pop_if_empty().extend([kind, &id.to_string()]);
    }
    page.into()
}

#[cfg(test)]
mod tests {
    use platform_api::Statement;

    use super::*;

    const QUESTION: Uuid = Uuid::from_u128(1);
    const ANALYSIS: Uuid = Uuid::from_u128(2);

    fn passage(number: u32, title: &str) -> Passage {
        Passage {
            number,
            analysis_id: ANALYSIS,
            title: title.to_owned(),
            added_on: jiff::civil::date(2026, 8, 1),
        }
    }

    fn statement(text: &str, passages: &[u32]) -> Statement {
        Statement {
            text: text.to_owned(),
            passages: passages.to_vec(),
        }
    }

    fn seen(html: &str) -> String {
        let mut seen = String::new();
        let mut tag = false;
        for character in html.chars() {
            match character {
                '<' => tag = true,
                '>' => tag = false,
                other if !tag => seen.push(other),
                _ => {}
            }
        }
        seen.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }

    #[test]
    fn an_answer_cites_its_sources_by_number() {
        let web: Url = "https://web.test/app/".parse().expect("web address");
        let state = QuestionState::Answered(Answer {
            statements: vec![
                statement("Cats eat <fish> & rice.", &[1, 2]),
                statement("They sleep\nall day.", &[2]),
            ],
            passages: vec![passage(1, "Cats & <b>dogs</b>"), passage(2, "Sleep")],
        });

        let shown = finished(&state, QUESTION, Some(&web));

        assert_eq!(
            shown.text,
            format!(
                "Cats eat &lt;fish&gt; &amp; rice. [1] [2]\n\n\
                 They sleep all day. [2]\n\n\
                 <b>Sources</b>\n\
                 <a href=\"https://web.test/app/documents/{ANALYSIS}\">[1]</a> \
                 Cats &amp; &lt;b&gt;dogs&lt;/\u{2060}b&gt; \u{b7} 2026-08-01\n\
                 <a href=\"https://web.test/app/documents/{ANALYSIS}\">[2]</a> \
                 Sleep \u{b7} 2026-08-01"
            )
        );
        assert!(shown.no_link_preview);
        assert_eq!(
            shown.reply_markup.expect("a button")["inline_keyboard"][0][0]["url"],
            format!("https://web.test/app/ask/{QUESTION}")
        );

        let bare = finished(&state, QUESTION, None);
        assert!(!bare.text.contains("<a "), "{}", bare.text);
        assert_eq!(bare.reply_markup, None);
    }

    /// The patterns are those of `MessageEntity.cpp` in tdlib, which the Bot API server uses.
    #[test]
    fn no_part_of_a_text_becomes_a_link() {
        for text in [
            "example.org",
            "see https://www.example.com/a.b?c=d#e now",
            "mail someone@example.org",
            "tg://resolve?domain=x",
            "@someone",
            "#tag",
            "$USD",
            "/start",
            "10.0.0.1:80",
        ] {
            let plain = plain(text);
            let characters: Vec<char> = plain.chars().collect();
            for pair in characters.windows(2) {
                assert!(
                    !matches!(pair, ['.' | '@' | '#' | '$' | '/' | ':', next]
                        if !matches!(next, ' ' | '\u{2060}')),
                    "{plain}"
                );
            }
            assert_eq!(plain.replace('\u{2060}', ""), text);
        }
        assert_eq!(plain("The end. Or not?"), "The end. Or not?");
    }

    /// The bound of Knowledge leaves no room for the invisible characters of a text full of names.
    #[test]
    fn a_message_never_passes_the_limit_and_counts_what_is_missing() {
        let state = QuestionState::Answered(Answer {
            statements: (0..6)
                .map(|_| statement(&"a.b/".repeat(100), &[10, 11, 12, 13]))
                .collect(),
            passages: (1..=12)
                .map(|number| passage(number, &"\u{1f408}.".repeat(50)))
                .collect(),
        });

        let shown = seen(&finished(&state, QUESTION, None).text);

        assert!(shown.encode_utf16().count() <= 4096);
        assert!(shown.contains("more sources"), "{shown}");
    }

    #[test]
    fn every_end_has_its_sentence() {
        let failed = |reason: &str, retry_at: Option<&str>| {
            QuestionState::Failed(QuestionFailure {
                reason: reason.to_owned(),
                retry_at: retry_at.map(|time| time.parse().expect("a time")),
            })
        };
        for (state, sentence) in [
            (
                QuestionState::NothingFound,
                "Your library says nothing about this.",
            ),
            (
                failed("limit_reached", Some("2026-08-30T00:00:01Z")),
                "The spending limit for AI is used up. Ask again after 2026-08-30 00:01 UTC.",
            ),
            (
                failed("limit_reached", None),
                "The spending limit for AI is used up. Only a higher limit helps.",
            ),
            (
                failed("provider_unavailable", None),
                "The model could not be asked. Ask again later.",
            ),
            (
                failed("invalid_answer", None),
                "The model gave no answer that passed the checks. Ask again, or in other words.",
            ),
            (
                failed("search_timeout", None),
                "The search took too long. Ask a shorter question.",
            ),
            (
                failed("expired", None),
                "The question waited too long for its turn. Ask it again.",
            ),
            (
                failed("a_later_reason", None),
                "This question has no answer. Ask it again later.",
            ),
            (
                QuestionState::Withdrawn,
                "A source of this answer was deleted, and the answer with it.",
            ),
            (
                QuestionState::Other,
                "This question has no answer. Ask it again later.",
            ),
        ] {
            assert_eq!(finished(&state, QUESTION, None).text, sentence);
        }
    }
}
