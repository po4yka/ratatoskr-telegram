//! Which stored files a sweep removes.

#![allow(clippy::expect_used, reason = "test assertions")]

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ratatoskr_identifiers::{BlobRef, MediaType};
use ratatoskr_telegram_blob_store::BlobStore;

/// The sweep compares only file times, so a fixed instant between the old files and the new ones is
/// enough: every file of a test is written long after it.
fn cutoff() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_hours(24)
}

async fn store(store: &BlobStore, bytes: &'static [u8]) -> BlobRef {
    let pdf = MediaType::parse("application/pdf").expect("media type");
    store
        .store(&pdf, &mut std::io::Cursor::new(bytes), None)
        .await
        .expect("stored")
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut open = vec![root.join("sha256"), root.join("staging")];
    while let Some(directory) = open.pop() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                open.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

fn make_old(paths: &[PathBuf]) {
    for path in paths {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH))
            .expect("old file");
    }
}

#[tokio::test]
async fn a_sweep_removes_old_attachments_and_the_rests_of_broken_downloads() {
    let root = tempfile::tempdir().expect("root");
    let blobs = BlobStore::open(root.path()).expect("store");
    let old = store(&blobs, b"an old attachment").await;
    std::fs::write(root.path().join("staging").join("broken.part"), b"half").expect("rest");
    make_old(&files(root.path()));
    let new = store(&blobs, b"a new attachment").await;

    // The bytes, the record beside them, and the rest of a download that never ended.
    assert_eq!(blobs.sweep(cutoff()).await.expect("sweep"), 3);
    assert!(blobs.verify(&old).is_err());
    blobs.verify(&new).expect("the new attachment stays");
    assert_eq!(files(root.path()).len(), 2);
    assert_eq!(blobs.sweep(cutoff()).await.expect("sweep"), 0);
}

/// The capture that follows the second message reads the same file, so it needs the whole time again.
#[tokio::test]
async fn an_attachment_that_was_sent_again_is_new_again() {
    let root = tempfile::tempdir().expect("root");
    let blobs = BlobStore::open(root.path()).expect("store");
    let first = store(&blobs, b"an attachment").await;
    make_old(&files(root.path()));
    let again = store(&blobs, b"an attachment").await;
    assert_eq!(first, again);

    assert_eq!(blobs.sweep(cutoff()).await.expect("sweep"), 0);
    blobs.verify(&again).expect("the attachment stays");
}

/// A process that died between the two files leaves one of them. The next message repairs it.
#[tokio::test]
async fn an_attachment_that_was_sent_again_gets_its_missing_record() {
    let root = tempfile::tempdir().expect("root");
    let blobs = BlobStore::open(root.path()).expect("store");
    let first = store(&blobs, b"an attachment").await;
    for path in files(root.path()) {
        if path
            .extension()
            .is_some_and(|extension| extension == "meta")
        {
            std::fs::remove_file(path).expect("record removed");
        }
    }
    assert!(blobs.verify(&first).is_err());
    store(&blobs, b"an attachment").await;
    blobs.verify(&first).expect("whole again");
}

/// While another process stores a file, a sweep waits. Otherwise it could look at the old file and
/// remove the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sweep_waits_for_the_process_that_stores() {
    let root = tempfile::tempdir().expect("root");
    let blobs = BlobStore::open(root.path()).expect("store");
    store(&blobs, b"an attachment").await;
    make_old(&files(root.path()));
    let lock = std::fs::File::create(root.path().join("lock")).expect("lock file");
    lock.lock().expect("locked");

    let sweeper = blobs.clone();
    let sweep = tokio::spawn(async move { sweeper.sweep(cutoff()).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!sweep.is_finished());
    assert_eq!(files(root.path()).len(), 2);
    drop(lock);
    assert_eq!(sweep.await.expect("joined").expect("sweep"), 2);
}
