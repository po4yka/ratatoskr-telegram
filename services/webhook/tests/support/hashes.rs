//! The content hash of the queued messages.

use sha2::{Digest as _, Sha256};
use telegram_persistence::outbound_jobs::MessagePayload;

/// Every queued message has the hash of its content next to it, and not the content again.
pub(crate) async fn assert_content_hashes(pool: &sqlx::PgPool) {
    let jobs: Vec<(String, String)> =
        sqlx::query_as("select payload::text, content_hash from telegram.outbound_jobs")
            .fetch_all(pool)
            .await
            .expect("queued jobs");
    assert!(!jobs.is_empty(), "nothing was queued");
    for (payload, content_hash) in jobs {
        let payload: MessagePayload = serde_json::from_str(&payload).expect("payload");
        let canonical = payload.canonical().expect("canonical payload");
        assert_eq!(content_hash, hex::encode(Sha256::digest(canonical)));
    }
}
