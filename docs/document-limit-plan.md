# Raise the folder document limit

Allow up to 1,000 active documents per member folder. A pending new upload reserves a slot, a replacement uses the existing slot, and documents in Trash count again when restored. The size limit is 1 GB per file.

## Implementation

1. Set the shared Rust limit to `1_000` so the workspace counter and Axum quota check use the same value.
2. Show the shared limit in the error returned when a new upload or restore would exceed the quota.

## Checks

- Verify that concurrent uploads reserve the last slot only once and a replacement can start at capacity.
- Build the Leptos preview and verify the `1000` denominator in the workspace counter.

## Verification

- Rust formatting, all three backend tests, and the Leptos build passed.
- In a test folder in Chrome, uploading the 1,000th document changed the counter to `1000 / 1000 documents`. The next new upload and a restore were rejected with the quota message. Replacing a document at capacity succeeded.
