//! The one-time code that signs a person in to the web client.

use std::time::Duration;

use jiff::Timestamp;
use reqwest::StatusCode;
use secrecy::SecretString;
use serde::Deserialize;

use crate::session::SessionSource;
use crate::{Client, ExchangeAssertionWire, PlatformError, bounded_json};

/// The `404` of a deployment that has no web sign-in. The account that is not linked has another code.
const ROUTE_NOT_FOUND: &str = "platform.route.not_found";
/// The assertion is redeemed at once, so it does not need the lifetime of a session.
const ASSERTION_LIFETIME: Duration = Duration::from_mins(5);
/// More than the documented fourteen characters, and still nothing that could fill a message.
const MAX_CODE_CHARS: usize = 64;

/// One sign-in code. Whoever holds it signs in as the user, so it never renders in a log.
#[derive(Debug, Clone)]
pub struct BrowserCode {
    /// ASCII letters, digits and dashes only, so it needs no escaping.
    pub code: SecretString,
    /// When the code stops working.
    pub expires_at: Timestamp,
}

#[derive(Deserialize)]
struct CodeWire {
    code: String,
    expires_at: Timestamp,
}

#[derive(Deserialize)]
struct ErrorCodeWire {
    code: String,
}

impl Client {
    /// Exchange one signed assertion for a sign-in code of its subject.
    ///
    /// # Errors
    ///
    /// [`PlatformError::RouteNotFound`] when the deployment has no web sign-in,
    /// [`PlatformError::NotFound`] when the account is not linked to an active user, and the rest of
    /// the taxonomy. No error quotes the answer, because an unreadable answer may hold a code.
    async fn issue_browser_code(&self, assertion: &str) -> Result<BrowserCode, PlatformError> {
        let response = self
            .http
            .post(self.url("/v1/sessions/browser/codes"))
            .json(&ExchangeAssertionWire { assertion })
            .send()
            .await
            .map_err(PlatformError::from_transport)?;
        if response.status() == StatusCode::NOT_FOUND {
            let refusal = bounded_json::<ErrorCodeWire>(response).await;
            return Err(match refusal {
                Ok(refusal) if refusal.code == ROUTE_NOT_FOUND => PlatformError::RouteNotFound,
                _ => PlatformError::NotFound,
            });
        }
        let issued: CodeWire = match bounded_json(crate::classify(response)?).await {
            // The text of a JSON error can quote the value it stopped at.
            Err(PlatformError::Json(_)) => return Err(PlatformError::MalformedFrame),
            other => other?,
        };
        let readable = (1..=MAX_CODE_CHARS).contains(&issued.code.len())
            && issued
                .code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        if !readable {
            return Err(PlatformError::MalformedFrame);
        }
        Ok(BrowserCode {
            code: SecretString::new(issued.code.into()),
            expires_at: issued.expires_at,
        })
    }
}

impl SessionSource {
    /// A sign-in code for `subject`. An account that Platform does not know is linked by the ordinary
    /// session exchange first, and then the code is asked for once more.
    ///
    /// # Errors
    ///
    /// [`PlatformError`]; see [`PlatformError::RouteNotFound`] for a deployment without web sign-in.
    pub async fn browser_code(&self, subject: &str) -> Result<BrowserCode, PlatformError> {
        match self.issue_code(subject).await {
            Err(PlatformError::NotFound) => {}
            answered => return answered,
        }
        // A cached session proves a link that Platform has lost since.
        self.forget(subject).await;
        self.session(subject).await?;
        self.issue_code(subject).await
    }

    async fn issue_code(&self, subject: &str) -> Result<BrowserCode, PlatformError> {
        let assertion = self.assertion(subject, ASSERTION_LIFETIME)?;
        self.client().issue_browser_code(&assertion).await
    }
}
