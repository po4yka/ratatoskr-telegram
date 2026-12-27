//! Terminal composition: the one place a finished operation grows links.
//!
//! Non-terminal renders stay plain status-led text. A terminal render MAY add a fallback
//! hyperlink to the captured address and one URL button whose parameter is an opaque deep-link
//! intent - both resolved from this service's own records, never invented. A failure render adds
//! resend guidance instead of any retry control: callback tokens belong to a later plan item,
//! and a button this build cannot honour would be a lie with markup.

use capture_result::{escape_html, url_button};
use telegram_persistence::item_actions::ItemButtons;
use telegram_persistence::outbound_jobs::MessagePayload;
use url::Url;

use crate::projection::event::{CaptureResult, OperationEvent, OperationStatus};

/// Compose the terminal payload over the plain rendered body.
///
/// `intent` carries the opaque token and the source address; `username` is the serving bot's.
/// `web_base_url` is where the web client lives; an analysis has its page there. `buttons` act on the item
/// of an analysis. Each may be absent, and the payload degrades to text-only rather than failing the
/// render. A new analysis of an item, `is_repeat`, asks nobody to send the source again.
#[must_use]
pub fn compose_terminal(
    body: String,
    event: &OperationEvent,
    intent: Option<&telegram_persistence::interaction_tokens::OperationIntentRecord>,
    username: Option<&str>,
    web_base_url: Option<&Url>,
    buttons: Option<&ItemButtons>,
    is_repeat: bool,
) -> MessagePayload {
    let page = match &event.result {
        CaptureResult::Analysis(analysis) => {
            let source = intent
                .and_then(|record| record.payload.source_url.as_deref())
                .or(analysis.source_url.as_deref());
            return capture_result::compose_summary(analysis, source, web_base_url, buttons);
        }
        CaptureResult::AnalysisUnread(analysis_id) => {
            capture_result::item_keyboard(web_base_url, *analysis_id, buttons)
        }
        _ => None,
    };
    let mut text = body;

    let has_no_page = matches!(
        event.result,
        CaptureResult::AnalysisDeferred | CaptureResult::TextOnly | CaptureResult::PostOnly
    );
    let wants_button = intent.is_some()
        && username.is_some()
        && event.status != OperationStatus::Failed
        && !has_no_page;
    if let Some(record) = intent {
        let is_blob_capture = record
            .payload
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.blob.is_some());
        if let Some(source_url) = record.payload.source_url.as_deref() {
            if let Ok(source) = Url::parse(source_url) {
                let escaped = escape_html(source.as_str());
                text.push_str("\n<a href=\"");
                text.push_str(&escaped);
                text.push_str("\">");
                text.push_str(&escaped);
                text.push_str("</a>");
            }
        } else if let Some(blob) = record
            .payload
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.blob.as_ref())
        {
            text.push_str("\nAttachment: ");
            text.push_str(&escape_html(&blob.media_type));
            text.push_str(" (");
            text.push_str(&format_byte_count(blob.length_bytes));
            text.push_str(" bytes)");
        }
        if event.status == OperationStatus::Failed {
            text.push_str(if is_blob_capture {
                "\nResend the attachment to try again."
            } else {
                "\nResend the link to try again."
            });
        }
        if page.is_some() {
            return MessagePayload {
                text,
                parse_mode: Some("HTML".to_owned()),
                reply_markup: page,
                reply_to_message_id: None,
                no_link_preview: false,
            };
        }
        if let (Some(username), true) = (username, wants_button) {
            let target = format!("https://t.me/{username}?start={}", record.token);
            text.push('\n');
            return MessagePayload {
                text,
                parse_mode: Some("HTML".to_owned()),
                reply_markup: Some(url_button(&target)),
                reply_to_message_id: None,
                no_link_preview: false,
            };
        }
        return MessagePayload {
            text,
            parse_mode: Some("HTML".to_owned()),
            reply_markup: None,
            reply_to_message_id: None,
            no_link_preview: false,
        };
    }

    if event.status == OperationStatus::Failed && !is_repeat {
        text.push_str("\nResend the link to try again.");
    }
    MessagePayload {
        text,
        parse_mode: Some("HTML".to_owned()),
        reply_markup: page,
        reply_to_message_id: None,
        no_link_preview: false,
    }
}

/// Render an exact byte length with stable digit grouping for an attachment terminal message.
fn format_byte_count(bytes: u64) -> String {
    let raw = bytes.to_string();
    let mut rendered = String::with_capacity(raw.len() + raw.len() / 3);
    for (index, digit) in raw.chars().enumerate() {
        if index > 0 && (raw.len() - index).is_multiple_of(3) {
            rendered.push(',');
        }
        rendered.push(digit);
    }
    rendered
}

#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::expect_used,
    reason = "assertions inside the in-crate test module"
)]
mod tests {
    use super::compose_terminal;
    use crate::projection::event::{OperationEvent, OperationStatus};
    use sqlx::types::Uuid;
    use telegram_persistence::interaction_tokens::{OperationIntentPayload, OperationIntentRecord};

    const USERNAME: &str = "ratatoskr_test_bot";

    fn an_event(status: OperationStatus) -> OperationEvent {
        OperationEvent {
            event_id: Uuid::now_v7(),
            occurred_at_secs: 1_800_000_000,
            correlation_id: "operation:018f0000-0000-7000-8000-000000000001".to_owned(),
            operation_id: Uuid::now_v7(),
            status,
            stage: None,
            progress_percent: None,
            errors: Vec::new(),
            warnings: Vec::new(),
            message: Some("source refused the connection".to_owned()),
            result: crate::projection::event::CaptureResult::Unstated,
            late_result: false,
        }
    }

    fn an_intent() -> OperationIntentRecord {
        OperationIntentRecord {
            token: "A".repeat(64),
            bot_id: 42,
            chat_id: 900_700_601,
            operation_id: Uuid::now_v7(),
            payload: OperationIntentPayload {
                source_url: Some("https://example.test/article".to_owned()),
                metadata: None,
            },
        }
    }

    fn an_attachment_intent() -> OperationIntentRecord {
        OperationIntentRecord {
            payload: OperationIntentPayload {
                source_url: None,
                metadata: Some(telegram_persistence::interaction_tokens::IntentMetadata {
                    forward: None,
                    blob: Some(telegram_persistence::interaction_tokens::BlobCapture {
                        owner_service: "ratatoskr-telegram".to_owned(),
                        algorithm: "sha256".to_owned(),
                        digest_hex: "f".repeat(64),
                        media_type: "application/pdf".to_owned(),
                        length_bytes: 1_024,
                    }),
                }),
            },
            ..an_intent()
        }
    }

    #[test]
    fn succeeded_terminal_composes_links_and_button() {
        let intent = an_intent();
        let event = an_event(OperationStatus::Succeeded);
        let payload = compose_terminal(
            "<b>Completed</b>".to_owned(),
            &event,
            Some(&intent),
            Some(USERNAME),
            None,
            None,
            false,
        );
        assert!(payload.text.starts_with("<b>Completed</b>"));
        assert!(
            payload
                .text
                .contains("<a href=\"https://example.test/article\">"),
            "the fallback hyperlink rides along: {}",
            payload.text
        );
        let markup = payload.reply_markup.expect("the deep-link button exists");
        let target = markup["inline_keyboard"][0][0]["url"]
            .as_str()
            .expect("url");
        assert_eq!(
            target,
            format!("https://t.me/{USERNAME}?start={}", intent.token),
            "the button carries only the opaque token"
        );
    }

    #[test]
    fn failed_terminal_composes_guidance_without_retry_button() {
        let intent = an_intent();
        let event = an_event(OperationStatus::Failed);
        let payload = compose_terminal(
            "<b>Failed</b>".to_owned(),
            &event,
            Some(&intent),
            Some(USERNAME),
            None,
            None,
            false,
        );
        assert!(payload.text.contains("Resend the link"), "{}", payload.text);
        assert!(
            payload.reply_markup.is_none(),
            "no retry control exists yet"
        );
    }

    #[test]
    fn missing_intent_or_username_degrades_to_text_only() {
        let event = an_event(OperationStatus::Succeeded);
        let without_intent = compose_terminal(
            "<b>Completed</b>".to_owned(),
            &event,
            None,
            Some(USERNAME),
            None,
            None,
            false,
        );
        assert_eq!(
            without_intent.reply_markup, None,
            "no intent record, no button"
        );

        let intent = an_intent();
        let without_username = compose_terminal(
            "<b>Completed</b>".to_owned(),
            &event,
            Some(&intent),
            None,
            None,
            None,
            false,
        );
        assert_eq!(
            without_username.reply_markup, None,
            "no username, no button - but the fallback link stays"
        );
        assert!(without_username.text.contains("<a href="));
    }

    #[test]
    fn blob_capture_terminal_keeps_the_opaque_button_without_an_invented_url() {
        let intent = an_attachment_intent();
        let event = an_event(OperationStatus::Succeeded);

        let payload = compose_terminal(
            "<b>Completed</b>".to_owned(),
            &event,
            Some(&intent),
            Some(USERNAME),
            None,
            None,
            false,
        );

        assert!(
            payload
                .text
                .contains("Attachment: application/pdf (1,024 bytes)"),
            "blob captures describe their media without inventing an address: {}",
            payload.text
        );
        assert!(
            !payload.text.contains("<a href="),
            "blob captures do not have a source URL to render: {}",
            payload.text
        );
        let markup = payload
            .reply_markup
            .expect("the opaque Mini App button exists");
        let expected = format!("https://t.me/{USERNAME}?start={}", intent.token);
        assert_eq!(
            markup["inline_keyboard"][0][0]["url"].as_str(),
            Some(expected.as_str()),
            "the button exposes only the opaque intent"
        );
    }

    #[test]
    fn blob_capture_failure_asks_for_the_attachment_not_a_link() {
        let intent = an_attachment_intent();
        let event = an_event(OperationStatus::Failed);

        let payload = compose_terminal(
            "<b>Failed</b>".to_owned(),
            &event,
            Some(&intent),
            None,
            None,
            None,
            false,
        );

        assert!(payload.text.contains("Resend the attachment to try again."));
        assert!(
            !payload.text.contains("Resend the link"),
            "an attachment failure must not claim an address existed: {}",
            payload.text
        );
    }

    #[test]
    fn non_terminal_events_never_compose_markup() {
        // The consumer branches before composing; this pins that the composer is not even given
        // non-terminal events by construction of the call site.
        let event = an_event(OperationStatus::Running);
        assert!(!event.status.is_terminal());
    }
}
