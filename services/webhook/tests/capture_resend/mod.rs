//! What a link or a file that was already sent does when it comes again in a new update.

use super::*;

const LINK: &str = "https://example.test/article";
const ANALYSIS_ID: &str = "018f0000-0000-7000-8000-000000000401";
/// An analysis that the fake Platform cannot return.
const UNREADABLE_ID: &str = "018f0000-0000-7000-8000-000000000499";
const IN_PROGRESS: &str =
    "<b>Already being worked on</b>\nThe earlier message of this item shows its progress.";
const SAVED: &str = "<b>Already saved</b>";
const UNKNOWN: &str = "<b>Already sent to Ratatoskr</b>\nIts state is not available right now. Send it again in a few minutes.";

/// The two reads of the fake Platform: an operation runs until a test says otherwise.
pub(super) fn reads() -> axum::Router<Arc<PlatformState>> {
    axum::Router::new()
        .route(
            "/v1/operations/{id}",
            axum::routing::get(
                |State(state): State<Arc<PlatformState>>,
                 axum::extract::Path(id): axum::extract::Path<String>| async move {
                    let known = state
                        .operations
                        .lock()
                        .expect("operations")
                        .get(&id)
                        .cloned();
                    match known {
                        Some(Value::Null) => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))),
                        Some(operation) => (StatusCode::OK, Json(operation)),
                        None => (StatusCode::OK, Json(operation("running", &json!([])))),
                    }
                },
            ),
        )
        .route(
            "/v1/library/items/{id}",
            axum::routing::get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    if id == UNREADABLE_ID {
                        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                    }
                    let analysis = json!({
                        "analysis_id": id,
                        "title": "Ravens & memory",
                        "result": {"summary": "They remember.", "key_points": [{"text": "Faces"}]},
                    });
                    (StatusCode::OK, Json(analysis))
                },
            ),
        )
}

fn operation(status: &str, results: &Value) -> Value {
    json!({"status": status, "errors": [], "warnings": [], "results": results})
}

/// Say what the `index`th operation of the ledger has become.
fn set(state: &PlatformState, index: usize, operation: Value) {
    state
        .operations
        .lock()
        .expect("operations")
        .insert(capture_submission::ledger_operation_id(index), operation);
}

async fn ledger_fixture() -> (Fixture, Arc<PlatformState>) {
    let (base_url, state) = platform_harness(CaptureAnswer::Ledger).await;
    let fixture = Fixture::create(&base_url, CaptureAnswer::Ledger, Arc::clone(&state)).await;
    (fixture, state)
}

/// Deliver one update and return the messages that it added.
async fn answers(fixture: &Fixture, update_id: i64, update: Value) -> Vec<String> {
    let before = outbound_bodies(fixture).await.len();
    fixture.deliver(update).await;
    assert_eq!(fixture.settled_state(update_id).await, "processed");
    outbound_bodies(fixture).await.split_off(before)
}

fn distinct_keys(state: &PlatformState) -> usize {
    state.ledger.lock().expect("ledger lock").len()
}

/// The address behind the button of the newest message.
async fn last_button(fixture: &Fixture) -> Option<String> {
    sqlx::query_scalar(
        "select payload->'reply_markup'->'inline_keyboard'->0->0->>'url'
         from telegram.outbound_jobs order by id desc limit 1",
    )
    .fetch_one(fixture.database.pool())
    .await
    .expect("the button")
}

async fn bound_operations(fixture: &Fixture) -> i64 {
    sqlx::query_scalar("select count(*) from telegram.message_bindings")
        .fetch_one(fixture.database.pool())
        .await
        .expect("binding count")
}

#[tokio::test]
async fn a_resend_of_a_running_capture_says_that_it_is_being_worked_on() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_001, message_update(11_001, LINK)).await;

    let link = answers(&fixture, 11_002, message_update(11_002, LINK)).await;
    assert_eq!(link, [IN_PROGRESS]);

    answers(&fixture, 11_003, pdf_document_update(11_003, "pdf", 128)).await;
    let file = answers(&fixture, 11_004, pdf_document_update(11_004, "pdf", 128)).await;
    assert_eq!(file, [IN_PROGRESS]);

    assert_eq!(distinct_keys(&state), 2, "no resend made an operation");
    let unbound: i64 = sqlx::query_scalar(
        "select count(*) from telegram.outbound_jobs
         where kind = 'send_message' and operation_id is null",
    )
    .fetch_one(fixture.database.pool())
    .await
    .expect("answers");
    assert_eq!(
        unbound, 2,
        "an answer must not take over the message of the operation"
    );
}

#[tokio::test]
async fn a_resend_of_a_finished_capture_shows_its_analysis_again() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_011, message_update(11_011, LINK)).await;
    let results =
        json!([{"result_kind": "knowledge.analysis", "target": format!("analysis:{ANALYSIS_ID}")}]);
    set(&state, 0, operation("succeeded", &results));

    for update_id in [11_012, 11_013] {
        let shown = answers(&fixture, update_id, message_update(update_id, LINK)).await;
        assert_eq!(
            shown,
            [
                "<b>Ravens &amp; memory</b>\n\nThey remember.\n\n\u{2022} Faces\n\n\
              <a href=\"https://example.test/article\">Source</a>"
            ]
        );
    }
    assert_eq!(
        last_button(&fixture).await.as_deref(),
        Some("https://web.test/documents/018f0000-0000-7000-8000-000000000401")
    );
    assert_eq!(distinct_keys(&state), 1);
}

#[tokio::test]
async fn a_resend_of_a_capture_without_an_analysis_says_that_it_is_saved() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_021, message_update(11_021, LINK)).await;
    let results = json!([{"result_kind": "content.document", "target": "document:1"}]);
    for (update_id, status) in [(11_022, "succeeded"), (11_023, "partially_succeeded")] {
        set(&state, 0, operation(status, &results));
        let shown = answers(&fixture, update_id, message_update(update_id, LINK)).await;
        assert_eq!(shown, [SAVED], "{status}");
    }
}

/// The user deleted the item, or its analysis failed for good. An analysis that only waits still comes.
#[tokio::test]
async fn a_resend_of_a_deleted_or_failed_item_starts_again() {
    let (fixture, state) = ledger_fixture().await;
    let first = answers(&fixture, 11_061, message_update(11_061, LINK)).await;
    let results = json!([{"result_kind": "content.document", "target": "document:1"}]);
    let warned = |code: &str| {
        let mut warned = operation("partially_succeeded", &results);
        warned["warnings"] = json!([{"code": code, "message": "No analysis."}]);
        warned
    };
    set(&state, 0, warned("knowledge.analysis.deferred"));
    let shown = answers(&fixture, 11_062, message_update(11_062, LINK)).await;
    assert_eq!(shown, [SAVED]);

    let mut removed = operation("succeeded", &results);
    removed["item_removed"] = json!(true);
    set(&state, 0, removed);
    let shown = answers(&fixture, 11_063, message_update(11_063, LINK)).await;
    assert_eq!(shown, first);
    set(&state, 1, warned("knowledge.analysis.invalid_output"));
    let shown = answers(&fixture, 11_064, message_update(11_064, LINK)).await;
    assert_eq!(shown, first);
    assert_eq!(distinct_keys(&state), 3);
}

/// The analysis that a resend shows again is a message of the item too.
#[tokio::test]
async fn a_summary_that_is_shown_again_belongs_to_its_capture() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_071, message_update(11_071, LINK)).await;
    let results =
        json!([{"result_kind": "knowledge.analysis", "target": format!("analysis:{ANALYSIS_ID}")}]);
    set(&state, 0, operation("succeeded", &results));
    answers(&fixture, 11_072, message_update(11_072, LINK)).await;
    let capture: String = sqlx::query_scalar(
        "select capture_id::text from telegram.message_bindings binding
         join telegram.outbound_jobs job using (operation_id) where binding.kind = 'notice'",
    )
    .fetch_one(fixture.database.pool())
    .await
    .expect("the binding of the summary");
    assert_eq!(capture, capture_submission::ledger_operation_id(0));
}

#[tokio::test]
async fn an_analysis_that_cannot_be_read_now_still_has_its_button() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_025, message_update(11_025, LINK)).await;
    let target = format!("analysis:{UNREADABLE_ID}");
    let results = json!([{"result_kind": "knowledge.analysis", "target": target}]);
    set(&state, 0, operation("succeeded", &results));
    let shown = answers(&fixture, 11_026, message_update(11_026, LINK)).await;
    assert_eq!(shown.len(), 1);
    assert!(shown[0].starts_with("<b>Already saved</b>\nIts analysis cannot be shown"));
    let page = format!("https://web.test/documents/{UNREADABLE_ID}");
    assert_eq!(last_button(&fixture).await, Some(page));
}

#[tokio::test]
async fn a_resend_whose_operation_cannot_be_read_is_still_answered() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_031, message_update(11_031, LINK)).await;
    set(&state, 0, Value::Null);
    let shown = answers(&fixture, 11_032, message_update(11_032, LINK)).await;
    assert_eq!(shown, [UNKNOWN]);
    assert_eq!(distinct_keys(&state), 1);
}

#[tokio::test]
async fn a_resend_after_a_failure_starts_again_as_often_as_it_fails() {
    let (fixture, state) = ledger_fixture().await;
    let first = answers(&fixture, 11_041, message_update(11_041, LINK)).await;

    set(&state, 0, operation("failed", &json!([])));
    let second = answers(&fixture, 11_042, message_update(11_042, LINK)).await;
    assert_eq!(
        second, first,
        "the new operation has its own acknowledgement"
    );
    assert_eq!(
        (distinct_keys(&state), bound_operations(&fixture).await),
        (2, 2)
    );

    let meanwhile = answers(&fixture, 11_043, message_update(11_043, LINK)).await;
    assert_eq!(meanwhile, [IN_PROGRESS], "the newest operation decides");
    assert_eq!(distinct_keys(&state), 2);

    set(&state, 1, operation("cancelled", &json!([])));
    let third = answers(&fixture, 11_044, message_update(11_044, LINK)).await;
    assert_eq!(third, first);
    assert_eq!(
        (distinct_keys(&state), bound_operations(&fixture).await),
        (3, 3)
    );

    set(&state, 2, operation("succeeded", &json!([])));
    let done = answers(&fixture, 11_045, message_update(11_045, LINK)).await;
    assert_eq!(done, [SAVED]);
}

#[tokio::test]
async fn a_file_that_failed_can_be_sent_again() {
    let (fixture, state) = ledger_fixture().await;
    let first = answers(&fixture, 11_051, pdf_document_update(11_051, "pdf", 128)).await;
    set(&state, 0, operation("failed", &json!([])));
    let second = answers(&fixture, 11_052, pdf_document_update(11_052, "pdf", 128)).await;
    assert_eq!(second, first);
    assert_eq!(distinct_keys(&state), 2);
}

/// The new operation is accepted, but its local record does not commit. The retry of the same
/// update converges on that operation instead of making a third one.
#[tokio::test]
async fn an_interrupted_new_attempt_converges_on_one_operation() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_061, message_update(11_061, LINK)).await;
    set(&state, 0, operation("failed", &json!([])));
    for statement in [
        "create sequence telegram.fault_once_for_test",
        "create function telegram.reject_once_for_test() returns trigger language plpgsql as $$
         begin
             if nextval('telegram.fault_once_for_test') = 1 then
                 raise exception 'synthetic one-shot failure';
             end if;
             return new;
         end $$",
        "create trigger reject_once_for_test before insert on telegram.outbound_jobs
         for each row execute function telegram.reject_once_for_test()",
    ] {
        sqlx::query(statement)
            .execute(fixture.database.pool())
            .await
            .expect("the one-shot fault");
    }
    let shown = answers(&fixture, 11_062, message_update(11_062, LINK)).await;
    assert_eq!(shown.len(), 1, "one acknowledgement: {shown:?}");
    assert!(shown[0].starts_with("<b>Capturing</b>"));
    assert_eq!(
        (distinct_keys(&state), bound_operations(&fixture).await),
        (2, 2)
    );
}

/// Telegram delivers an update again, and a worker processes one again that already had its effect.
#[tokio::test]
async fn the_same_update_again_changes_and_sends_nothing() {
    let (base_url, state) = platform_harness(CaptureAnswer::Ledger).await;
    let (fixture, mut receiver, context) = Fixture::prepare(&base_url).await;
    for update_id in [11_071, 11_072] {
        fixture.deliver(message_update(update_id, LINK)).await;
        let update = receiver.recv().await.expect("the admitted update");
        intake::process_one(&fixture.database.database, &update, Some(&context)).await;
        let sent = outbound_bodies(&fixture).await;

        // The first operation fails meanwhile, which would make a new attempt possible.
        set(&state, 0, operation("failed", &json!([])));
        fixture.deliver(message_update(update_id, LINK)).await;
        assert!(receiver.try_recv().is_err(), "a duplicate is not queued");
        intake::process_one(&fixture.database.database, &update, Some(&context)).await;
        assert_eq!(outbound_bodies(&fixture).await, sent);
        assert_eq!(fixture.settled_state(update_id).await, "processed");
        set(&state, 0, operation("running", &json!([])));
    }
    assert_eq!(distinct_keys(&state), 1);
}

/// Telegram reports an edit also when nobody edited the message, so it is no request to answer.
#[tokio::test]
async fn an_edited_message_with_a_known_link_stays_quiet() {
    let (fixture, state) = ledger_fixture().await;
    answers(&fixture, 11_081, message_update(11_081, LINK)).await;
    let edited = |update_id: i64| {
        let mut update = message_update(update_id, LINK);
        let mut message = update["message"].take();
        message["edit_date"] = json!(1_760_000_500_i64);
        json!({"update_id": update_id, "edited_message": message})
    };
    let none: [String; 0] = [];
    assert_eq!(answers(&fixture, 11_082, edited(11_082)).await, none);
    set(&state, 0, operation("failed", &json!([])));
    assert_eq!(answers(&fixture, 11_083, edited(11_083)).await, none);
    assert_eq!(distinct_keys(&state), 1);
}
