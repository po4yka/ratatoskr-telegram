# Attachment ingestion

How a PDF from an authorized private chat is checked, downloaded, stored and submitted as a capture,
and what the sender reads for every other attachment.

## What is accepted

- Only a document with the MIME type `application/pdf` is ingested.
- A photo, a document with another MIME type or with none, a video, voice message, audio, animation,
  video note or sticker gets exactly one static HTML reply. It says that the type is not supported and
  that a PDF document with a text layer is. The update settles `processed`, without a Bot API file
  request, session exchange or capture call.
- Photos are refused on purpose, because image capture needs OCR.
- A PDF whose declared size is above `RATATOSKR__INGESTION__MAX_ATTACHMENT_BYTES` gets one reply that names the
  limit. No file transfer starts, and the update settles `processed`.

## Download and storage

- The file is resolved through the Bot API and streamed to the blob store without loading it whole into
  memory. The SHA-256 digest is computed over the received bytes in the same pass.
- The transfer stops as soon as more bytes arrive than the limit allows, even when the declared size was
  smaller or absent. The update settles `failed`, and no blob is published for the partial bytes.
- The store belongs to this service and is content addressed. Bytes are staged first, then finalized as
  `sha256/<first two hex characters>/<the rest>`. Storing the same bytes again adds no copy and gives
  the same reference.
- Every reference is a `BlobRef`: owner service `ratatoskr-telegram`, the `sha256` digest in hex, a media
  type without parameters, and the byte length. The length equals the number of received bytes. A
  reference never holds a host, a path, a credential or an expiry.
- The store can verify a blob against its reference: owner, algorithm, digest, media type and length.
- When the file cannot be resolved, downloaded or stored, or its media type cannot be parsed, the sender
  gets one static reply that the attachment could not be read and should be sent again. The update
  settles `failed`, and no submission names a blob that was not stored.

## Removal of old files

- The webhook removes a stored file 8 days after it was last stored, and the record beside it. It looks
  at start and once a day. A rest of a broken download in `staging` goes the same way.
- The extractor copies the bytes while the capture runs. A command that waits on the bus is dropped
  after 7 days, so no command reads a file that is gone.
- Storing the same bytes again starts the 8 days again, and it writes a missing record.
- Storing and removing exclude each other through the file `lock` in the root of the store.
- Nothing else reads the bytes. The deep link of a capture names the media type and the length from the
  intent record, a resend asks Platform for the state, and a new capture downloads the file again.
- A file that cannot be removed does not keep the others. The error is logged with the class
  `attachment_sweep_failed`, and the next pass tries again.

## Submission

- A stored PDF goes to `POST /v1/captures/blobs` with the `BlobRef` in the `blob` member and no URL. A URL
  capture goes to `POST /v1/captures` with a `url` member.
- The acknowledgement, binding, intent, follow-up and the answer to a resend are the same as in
  [Article capture](article-capture.md).
- The idempotency key covers the exact body. The same PDF sent twice gives one operation.
  The same PDF sent plain and then forwarded gives two, with two acknowledgements. The same bytes with
  another media type give another operation.
- A submission has an `origin` member only when the message is a forward. It holds the forward
  provenance and nothing else: never `owner_service`, `digest`, `media_type`, `length_bytes` or `blob`.
  The intent record of this service keeps the full metadata.

## Failure replies

- Every failed capture, URL or PDF, produces exactly one static reply:

| Cause | Reply |
|---|---|
| A transient class after the last attempt | The service is temporarily unavailable and the item was not saved |
| A permanent refusal | The item could not be saved |

- The reply is enqueued before the update settles `failed`. If the reply cannot be enqueued, the update
  still settles `failed`.
- An accepted capture whose local records are still pending keeps its retry path and gets no failure
  reply.
- No reply holds text from the failure, the request or Platform's answer.

Tests: `crates/blob-store/tests/sweep.rs`, `services/webhook/tests/interaction_cleanup.rs`,
`services/webhook/tests/capture_attachments/mod.rs`,
`services/webhook/tests/capture_failures/mod.rs`,
`services/webhook/tests/capture_submission/mod.rs`, `crates/platform-api/tests/client.rs`,
`crates/bot-api/tests/client.rs`.
