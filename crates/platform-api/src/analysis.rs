//! One finished analysis, read for the person who asked for it.

use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::session::SessionSource;
use crate::{Client, OperationSnapshotView, PlatformError, bounded_json};

/// The parts of an analysis that a message shows. Every text is untrusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    /// The identity that the library and the web client use.
    pub analysis_id: Uuid,
    /// The title of the document, when it has one.
    pub title: Option<String>,
    /// The summary, when the family of the analysis has one.
    pub summary: Option<String>,
    /// The key points in order; empty for a family without them.
    pub key_points: Vec<String>,
    /// What the source is, for example `article`.
    pub family: Option<String>,
    /// The address of the source, when it has one.
    pub source_url: Option<String>,
    /// The analysis that the library shows for the source now, when it is another one.
    pub newer_analysis_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct AnalysisWire {
    analysis_id: Uuid,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    source_url: Option<String>,
    #[serde(default)]
    newer_analysis_id: Option<Uuid>,
    /// Its shape belongs to the family, so only the two members above are looked for.
    result: Value,
}

impl From<AnalysisWire> for Analysis {
    fn from(wire: AnalysisWire) -> Self {
        let text = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        Self {
            analysis_id: wire.analysis_id,
            title: wire
                .title
                .map(|title| title.trim().to_owned())
                .filter(|title| !title.is_empty()),
            summary: text(wire.result.get("summary")),
            key_points: wire
                .result
                .get("key_points")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|point| text(point.get("text")))
                .collect(),
            family: wire.family,
            source_url: wire.source_url,
            newer_analysis_id: wire.newer_analysis_id,
        }
    }
}

impl Client {
    /// Read one analysis of the authenticated user.
    ///
    /// # Errors
    ///
    /// [`PlatformError::NotFound`] when the user has no such analysis, and the rest of the taxonomy.
    pub async fn read_analysis(
        &self,
        session: &str,
        analysis_id: Uuid,
    ) -> Result<Analysis, PlatformError> {
        let response = self
            .send(
                self.http
                    .get(self.url(&format!("/v1/library/items/{analysis_id}")))
                    .bearer_auth(session),
            )
            .await?;
        bounded_json::<AnalysisWire>(response)
            .await
            .map(Analysis::from)
    }
}

impl SessionSource {
    /// Read one analysis as `subject`.
    ///
    /// # Errors
    ///
    /// [`PlatformError`]. A refused credential is dropped, so the next attempt exchanges a new one.
    pub async fn analysis(
        &self,
        subject: &str,
        analysis_id: Uuid,
    ) -> Result<Analysis, PlatformError> {
        let session = self.credential(subject).await?;
        let read = self.client().read_analysis(&session, analysis_id).await;
        if matches!(read, Err(PlatformError::Unauthenticated)) {
            self.invalidate_credential(subject, &session).await;
        }
        read
    }

    /// Read one operation as `subject`.
    ///
    /// # Errors
    ///
    /// [`PlatformError`]. A refused credential is dropped, so the next attempt exchanges a new one.
    pub async fn operation(
        &self,
        subject: &str,
        operation_id: Uuid,
    ) -> Result<OperationSnapshotView, PlatformError> {
        let session = self.credential(subject).await?;
        let read = self.client().read_operation(&session, operation_id).await;
        if matches!(read, Err(PlatformError::Unauthenticated)) {
            self.invalidate_credential(subject, &session).await;
        }
        read
    }
}
