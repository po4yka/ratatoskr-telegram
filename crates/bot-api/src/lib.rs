//! The typed Telegram Bot API client boundary: every call this service makes to Telegram goes
//! through here and nowhere else.
//!
//! [`Client`] exposes the methods the interaction flows need — `get_me`, `set_webhook`,
//! `send_message`, `edit_message_text`, `delete_message`, `answer_callback_query`,
//! `send_chat_action` — over the
//! pinned `teloxide` dependency. Failures surface as [`BotApiError`], a closed taxonomy of
//! network, rate-limit, API and parse classes; nothing in its rendering carries the bot token,
//! which travels only inside request URL paths and is never logged by this crate.
//!
//! Update payloads deserialize into the re-exported teloxide types ([`Update`], [`UpdateKind`]):
//! a well-formed envelope with an unknown kind parses as [`UpdateKind::Error`] — unsupported input,
//! not malformed input — which is exactly the split admission needs.
//!
//! Tests never contact Telegram: the base URL points at a harness server serving recorded
//! fixtures.

mod tls;

use std::time::Duration;

use secrecy::{ExposeSecret as _, SecretString};
use teloxide::requests::{Request as _, Requester};
use thiserror::Error as ThisError;
use url::Url;

pub use teloxide::types::{
    CallbackQuery, Chat, ChatAction, ChatId, ChatKind, File, MaybeInaccessibleMessage, Me, Message,
    MessageId, MessageOrigin, Update, UpdateKind, User,
};

/// Presentation beyond plain text for one outgoing message.
///
/// Deliberately wire-neutral: parse mode is the API's label (`HTML`), the keyboard is the exact
/// JSON the API expects under `reply_markup`. Keeping this crate free of higher-level rendering
/// types lets the outbound queue store the payload verbatim and every layer pass it through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageOptions {
    /// The parse mode label, e.g. `HTML`.
    pub parse_mode: Option<String>,
    /// The inline keyboard layout as the Bot API's `reply_markup` JSON.
    pub reply_markup: Option<serde_json::Value>,
    /// The message in the same chat that a sent message answers. An edit ignores it.
    pub reply_to: Option<MessageId>,
    /// Show no preview of a link in the text.
    pub no_link_preview: bool,
}

impl MessageOptions {
    /// HTML parse mode without a keyboard.
    #[must_use]
    pub fn html() -> Self {
        Self {
            parse_mode: Some("HTML".to_owned()),
            reply_markup: None,
            reply_to: None,
            no_link_preview: false,
        }
    }
}

/// Why one Bot API call failed. Closed, extendable, and safe to render: no variant carries the
/// token or a full response body.
#[derive(Debug, ThisError)]
#[non_exhaustive]
pub enum BotApiError {
    /// Transport failed: connection refused, DNS, reset stream, or the configured timeout fired.
    /// Retryable after backoff.
    #[error("the Bot API endpoint could not be reached")]
    Network(#[source] Arc<reqwest::Error>),

    /// Telegram asked for a pause (`429` + `retry_after`). The delay is authoritative.
    #[error("the Bot API rate limit was hit")]
    RateLimited {
        /// How long to wait before repeating the call.
        retry_after: Duration,
    },

    /// Telegram answered with an error body. The description is theirs, one line, no secrets.
    #[error("the Bot API rejected the call: {description}")]
    Api {
        /// Telegram's own error text (e.g. `Bad Request: chat not found`).
        description: String,
    },

    /// The group migrated to a supergroup; repeat against the new chat id.
    #[error("the chat migrated to a supergroup")]
    ChatMigrated {
        /// The supergroup chat id Telegram redirected to.
        to: ChatId,
    },

    /// A response could not be parsed as the Bot API answered it. Never retryable as-is.
    #[error("a Bot API response could not be parsed")]
    Json,

    /// A local file transfer failed underneath a call. No method this crate exposes today moves
    /// files, so this rides along for totality rather than pretending a transport or API failure
    /// happened.
    #[error("a local file transfer failed")]
    Io(#[source] Arc<std::io::Error>),
}

use std::sync::Arc;

impl BotApiError {
    /// Maps the client library's error onto the taxonomy.
    fn map(error: teloxide::RequestError) -> Self {
        match error {
            teloxide::RequestError::RetryAfter(seconds) => Self::RateLimited {
                retry_after: seconds.duration(),
            },
            teloxide::RequestError::MigrateToChatId(chat_id) => Self::ChatMigrated { to: chat_id },
            teloxide::RequestError::Api(api_error) => Self::Api {
                description: api_error.to_string(),
            },
            teloxide::RequestError::Network(source) => Self::Network(source),
            teloxide::RequestError::InvalidJson { source: _, raw: _ } => Self::Json,
            teloxide::RequestError::Io(source) => Self::Io(source),
        }
    }
}

/// One authenticated handle over the Bot API. Cheap to clone; share it.
#[derive(Debug, Clone)]
pub struct Client {
    bot: teloxide::Bot,
    /// The HTTP stack used for file downloads, which bypass teloxide's method routing.
    http: reqwest::Client,
    /// The Bot API origin without a trailing slash; file downloads append `/file/bot…/path`.
    origin: reqwest::Url,
    /// The bot credential, kept for the download URL path only. It never renders or logs.
    token: Arc<SecretString>,
}

impl Client {
    /// Build a client against `base_url` with `timeout` as the whole-call budget.
    ///
    /// `base_url` is the deployment's Bot API origin — `https://api.telegram.org` in production, a
    /// loopback harness in tests (rule V9 keeps that choice honest). The token lives in request
    /// paths by Bot API contract; this crate never logs URLs.
    ///
    /// # Errors
    ///
    /// [`BotApiError::Network`] when the HTTP client stack cannot be built (TLS backend
    /// initialisation), or [`BotApiError::Json`] when `base_url` does not parse — unreachable for a
    /// configuration that passed validation, kept total anyway.
    pub fn new(
        token: &SecretString,
        base_url: &Url,
        timeout: Duration,
    ) -> Result<Self, BotApiError> {
        let http = tls::with_tls(reqwest::ClientBuilder::new())
            .timeout(timeout)
            .build()
            .map_err(|error| BotApiError::Network(Arc::new(error)))?;

        // teloxide appends `/bot<token>/<method>` to this origin; a trailing slash would double up
        // the separator exactly as it refuses to in its own env loader.
        let trimmed = base_url.as_str().trim_end_matches('/');
        let api_url = reqwest::Url::parse(trimmed).map_err(|_| BotApiError::Json)?;

        Ok(Self {
            bot: teloxide::Bot::with_client(token.expose_secret(), http.clone())
                .set_api_url(api_url),
            http,
            origin: reqwest::Url::parse(trimmed).map_err(|_| BotApiError::Json)?,
            token: Arc::new(SecretString::new(token.expose_secret().to_owned().into())),
        })
    }

    /// The bot's own identity. Startup calls this once: it validates the credential and yields the
    /// bot id update deduplication keys on.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn get_me(&self) -> Result<Me, BotApiError> {
        self.bot.get_me().send().await.map_err(BotApiError::map)
    }

    /// Register the delivery URL Telegram should POST updates to, optionally carrying the webhook
    /// secret Telegram will echo back on every delivery.
    ///
    /// An operational write by nature: callers invoke it explicitly, never as a side effect.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn set_webhook(
        &self,
        url: &Url,
        secret: Option<&SecretString>,
    ) -> Result<(), BotApiError> {
        use teloxide::payloads::SetWebhookSetters as _;

        let request = self.bot.set_webhook(url.clone());
        let request = match secret {
            Some(secret) => request.secret_token(secret.expose_secret()),
            None => request,
        };
        request.send().await.map(|_| ()).map_err(BotApiError::map)
    }

    /// Send a message, optionally carrying parse mode and an inline keyboard.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn send_message(
        &self,
        chat_id: ChatId,
        text: &str,
        options: Option<&MessageOptions>,
    ) -> Result<Message, BotApiError> {
        use teloxide::payloads::SendMessageSetters as _;

        let request = self.bot.send_message(chat_id, text);
        let request = match options {
            Some(o) => {
                let request = match o.parse_mode.as_deref() {
                    Some("HTML") => request.parse_mode(teloxide::types::ParseMode::Html),
                    _ => request,
                };
                match &o.reply_markup {
                    Some(markup) => request.reply_markup(keyboard_of(markup)?),
                    None => request,
                }
            }
            None => request,
        };
        let request = match options.and_then(|options| options.reply_to) {
            Some(answered) => request.reply_parameters(
                teloxide::types::ReplyParameters::new(answered).allow_sending_without_reply(),
            ),
            None => request,
        };
        let request = match options {
            Some(options) if options.no_link_preview => {
                request.link_preview_options(link_preview_off())
            }
            _ => request,
        };
        request.send().await.map_err(BotApiError::map)
    }

    /// Replace one sent message's text - and its presentation - in place.
    ///
    /// # Errors
    ///
    /// As the taxonomy above; `message is not modified` arrives as an [`BotApiError::Api`].
    pub async fn edit_message_text(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        text: &str,
        options: Option<&MessageOptions>,
    ) -> Result<Message, BotApiError> {
        use teloxide::payloads::EditMessageTextSetters as _;

        let request = self.bot.edit_message_text(chat_id, message_id, text);
        let request = match options {
            Some(o) => {
                let request = match o.parse_mode.as_deref() {
                    Some("HTML") => request.parse_mode(teloxide::types::ParseMode::Html),
                    _ => request,
                };
                match &o.reply_markup {
                    Some(markup) => request.reply_markup(keyboard_of(markup)?),
                    None => request,
                }
            }
            None => request,
        };
        let request = match options {
            Some(options) if options.no_link_preview => {
                request.link_preview_options(link_preview_off())
            }
            _ => request,
        };
        request.send().await.map_err(BotApiError::map)
    }

    /// Delete one message of the bot.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn delete_message(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
    ) -> Result<(), BotApiError> {
        self.bot
            .delete_message(chat_id, message_id)
            .send()
            .await
            .map(|_| ())
            .map_err(BotApiError::map)
    }

    /// Acknowledge a callback query so the sender's spinner stops.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn answer_callback_query(&self, callback_query_id: &str) -> Result<(), BotApiError> {
        use teloxide::types::CallbackQueryId;
        self.bot
            .answer_callback_query(CallbackQueryId(callback_query_id.to_owned()))
            .send()
            .await
            .map(|_| ())
            .map_err(BotApiError::map)
    }

    /// Show a transient activity indicator in a chat (e.g. `typing`).
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn send_chat_action(
        &self,
        chat_id: ChatId,
        action: ChatAction,
    ) -> Result<(), BotApiError> {
        self.bot
            .send_chat_action(chat_id, action)
            .send()
            .await
            .map(|_| ())
            .map_err(BotApiError::map)
    }

    /// Resolve one uploaded file's transfer metadata: the Bot API answers with the server-side
    /// path the bounded [`Client::download_file`] streams from.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn get_file(&self, file_id: &str) -> Result<File, BotApiError> {
        self.bot
            .get_file(teloxide::types::FileId(file_id.to_owned()))
            .send()
            .await
            .map_err(BotApiError::map)
    }

    /// Open the byte stream for one resolved file path. The token-bearing URL is assembled and
    /// consumed inside this boundary; failures surface as taxonomy classes without echoing it.
    ///
    /// The returned stream yields exactly the served bytes and ends when the response does; body
    /// transport faults arrive as ordinary `std::io` errors mid-read.
    ///
    /// # Errors
    ///
    /// As the taxonomy above.
    pub async fn download_file(&self, file_path: &str) -> Result<DownloadStream, BotApiError> {
        let mut url = self.origin.clone();
        url.set_path(&format!(
            "/file/bot{}/{file_path}",
            self.token.expose_secret()
        ));

        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| BotApiError::Network(Arc::new(error)))?;
        if !response.status().is_success() {
            // Status only: the body of a failed file request is provider detail, not user or log
            // material, and it must never carry the credential-bearing path back out.
            return Err(BotApiError::Api {
                description: format!("the file endpoint answered {}", response.status()),
            });
        }

        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        tokio::spawn(stream_response_body(response, sender));
        Ok(DownloadStream {
            receiver,
            active: None,
        })
    }
}

async fn stream_response_body(
    mut response: reqwest::Response,
    sender: tokio::sync::mpsc::Sender<std::io::Result<Vec<u8>>>,
) {
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return,
            Err(_) => {
                // Class, never the URL or provider error text.
                let _ = sender
                    .send(Err(std::io::Error::other("the file transfer failed")))
                    .await;
                return;
            }
        };
        if sender.send(Ok(chunk.to_vec())).await.is_err() {
            return; // the consumer dropped the stream
        }
    }
}

/// The streaming body of one file download: an [`tokio::io::AsyncRead`] that yields exactly the
/// served bytes and ends when the response does.
#[derive(Debug)]
pub struct DownloadStream {
    receiver: tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    active: Option<Vec<u8>>,
}

impl tokio::io::AsyncRead for DownloadStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.active.as_ref().is_none_or(Vec::is_empty) {
            let next = std::task::ready!(this.receiver.poll_recv(cx));
            let chunk = match next {
                Some(Ok(chunk)) => chunk,
                Some(Err(error)) => return std::task::Poll::Ready(Err(error)),
                None => return std::task::Poll::Ready(Ok(())),
            };
            this.active = Some(chunk);
        }
        if let Some(active) = this.active.as_mut() {
            let take = active.len().min(buf.remaining());
            let drained: Vec<u8> = active.drain(..take).collect();
            buf.put_slice(&drained);
        }
        std::task::Poll::Ready(Ok(()))
    }
}

const fn link_preview_off() -> teloxide::types::LinkPreviewOptions {
    teloxide::types::LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    }
}

/// Deserialize a stored keyboard layout into teloxide's typed markup.
///
/// # Errors
///
/// [`BotApiError::Json`] when the value is not a keyboard layout, which would mean a stored
/// payload was corrupted rather than bad input here.
fn keyboard_of(
    value: &serde_json::Value,
) -> Result<teloxide::types::InlineKeyboardMarkup, BotApiError> {
    serde_json::from_value(value.clone()).map_err(|_| BotApiError::Json)
}
