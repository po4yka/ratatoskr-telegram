//! The message that shows one finished analysis.

use platform_api::Analysis;
use telegram_persistence::item_actions::ItemButtons;
use telegram_persistence::outbound_jobs::MessagePayload;
use url::Url;
use uuid::Uuid;

/// The budget of the visible text. Telegram allows 4096 after it parsed the entities, so tags and
/// escapes do not count. UTF-16 units never undercount a character.
const VISIBLE_CAP: usize = 3900;
/// The most of a title that is shown; the library shows as much.
const TITLE_CAP: usize = 256;
/// The most of a summary that is shown, which is also the most an article summary may have.
const SUMMARY_CAP: usize = 2000;
/// Held back for the line that counts the key points that did not fit, and for the source link.
const TAIL_RESERVE: usize = 32;

/// Compose title, summary, key points and the buttons.
///
/// A key point is shown whole or counted, never cut. The title and the summary are cut at their caps,
/// because they are bounded by the producer and nothing useful follows a missing one.
#[must_use]
pub fn compose_summary(
    analysis: &Analysis,
    source_url: Option<&str>,
    web_base_url: Option<&Url>,
    buttons: Option<&ItemButtons>,
) -> MessagePayload {
    let title = clip(analysis.title.as_deref().unwrap_or("Analysis"), TITLE_CAP);
    let mut used = units(&title);
    let mut text = format!("<b>{}</b>", escape_html(&title));

    if let Some(summary) = analysis.summary.as_deref() {
        let summary = clip(summary, SUMMARY_CAP);
        used += 2 + units(&summary);
        text.push_str("\n\n");
        text.push_str(&escape_html(&summary));
    } else if analysis.key_points.is_empty() {
        text.push_str("\n\nThe analysis is ready.");
    }

    let mut shown = 0;
    for point in &analysis.key_points {
        let line = format!("\n\u{2022} {point}");
        if used + units(&line) + TAIL_RESERVE > VISIBLE_CAP {
            break;
        }
        if shown == 0 {
            text.push('\n');
        }
        used += units(&line);
        text.push_str(&escape_html(&line));
        shown += 1;
    }
    let left = analysis.key_points.len() - shown;
    if left > 0 {
        text.push_str("\n+");
        text.push_str(&left.to_string());
        text.push_str(" more");
    }
    if let Some(source) = source_url.and_then(|source| Url::parse(source).ok()) {
        text.push_str("\n\n<a href=\"");
        text.push_str(&escape_html(source.as_str()));
        text.push_str("\">Source</a>");
    }

    MessagePayload {
        text,
        parse_mode: Some("HTML".to_owned()),
        reply_markup: item_keyboard(web_base_url, analysis.analysis_id, buttons),
        reply_to_message_id: None,
        no_link_preview: false,
    }
}

/// The way to the page of one analysis in the web client, and the buttons that act on its item. Each half
/// is there when it is known.
#[must_use]
pub fn item_keyboard(
    web_base_url: Option<&Url>,
    analysis_id: Uuid,
    buttons: Option<&ItemButtons>,
) -> Option<serde_json::Value> {
    let page = web_base_url.map(|base| {
        let mut page = base.clone();
        if let Ok(mut path) = page.path_segments_mut() {
            path.pop_if_empty()
                .extend(["documents", &analysis_id.to_string()]);
        }
        serde_json::json!([{"text": "Open", "url": page.as_str()}])
    });
    let actions = buttons.map(|buttons| {
        serde_json::json!([
            {"text": "Analyse again", "callback_data": buttons.repeat},
            {"text": "Delete\u{2026}", "callback_data": buttons.delete},
        ])
    });
    let rows: Vec<_> = page.into_iter().chain(actions).collect();
    (!rows.is_empty()).then(|| serde_json::json!({ "inline_keyboard": rows }))
}

/// The inline-keyboard JSON carrying exactly one URL button.
#[must_use]
pub fn url_button(target: &str) -> serde_json::Value {
    serde_json::json!({
        "inline_keyboard": [[{"text": "Open", "url": target}]]
    })
}

/// Escape the five characters Telegram's HTML parse mode treats specially.
#[must_use]
pub fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The start of `text` that fits `cap`, with an ellipsis when something is missing.
fn clip(text: &str, cap: usize) -> String {
    if units(text) <= cap {
        return text.to_owned();
    }
    let mut left = cap.saturating_sub(1);
    let mut clipped: String = text
        .chars()
        .take_while(|character| {
            let width = character.len_utf16();
            let fits = width <= left;
            left = left.saturating_sub(width);
            fits
        })
        .collect();
    clipped.push('\u{2026}');
    clipped
}
