# BPM Appellete project guide

BPM Appellete is a Rust workspace based on the [Leptos Axum workspace starter](https://github.com/leptos-rs/start-axum-workspace). The browser entry point and shared Leptos views live in `frontend/`. Axum, PIN verification, sessions, and SQLite migrations live in `backend/`.

## Run the local pilot

From the project directory in Ubuntu, create a local `.env` with two independent secrets the first time you run the app.

```sh
umask 077
(set -C; printf 'BPM_TEAM_KEY=%s\nBPM_PIN_SECRET=%s\n' "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" > .env)
cargo leptos watch
```

Open `http://127.0.0.1:3000/team/<BPM_TEAM_KEY>` using the team key from `.env`. The dashboard lists the ten team folders in two columns on desktop and one on phones. **Search folders** matches names regardless of capitalization and extra spaces.

Select a folder to open its named PIN dialog. On first use, enter the shared starter PIN `1234` and choose **Continue**. Set and confirm a new six-digit PIN, then choose **Save PIN**. The first completed setup claims that folder. Leading zeros are valid. On later visits, enter the saved six-digit PIN. Three incorrect PINs pause attempts for that folder for 30 seconds. An unlocked folder opens on its own page. **Lock folder** in the workspace header ends access from that browser session and returns to the dashboard.

The default local database is `data/bpm.sqlite3`. Keep the PIN secret with the database so the stored PIN hashes remain verifiable. To revoke the team link, change `BPM_TEAM_KEY` and restart the service.

## Store documents

The local pilot keeps file bytes in the `objects` directory beside the SQLite database, normally `data/objects`. In **Documents**, use **Upload** or drop files onto the upload area. Progress appears above the file list. In **Pending uploads**, choose **Resume** and select the same file, or choose **Cancel upload**. Unfinished uploads expire after 24 hours.

Select **Download** on a file row to save it using its current display name. Open **Manage** to rename it, replace it, or move it to Trash. Switch to the **Trash** view to restore a file when its name is available and the folder has room.

Each folder holds up to 1,000 active documents, and the counter shows the active count. Each file can be up to 1,000,000,000 bytes. Pending new uploads reserve slots and replacements use the existing slot. Files in Trash count again when restored. Trash and superseded versions are retained pending a retention decision.

For a ZIP, **Download** sets the file modification dates inside the downloaded copy to the current time in your browser’s time zone. **Manage → Download original ZIP** serves the exact uploaded archive, including password-protected and signed ZIPs.

For cloud storage, set all four `BPM_R2_*` values from [.env.example](../.env.example). Use the S3 endpoint for a private Cloudflare R2 bucket and credentials scoped to object read and write in that bucket. New uploads go directly to that bucket in signed parts. The app verifies the completed object before publishing the file and signs short-lived download URLs for original files. The service reads ZIPs when updating their timestamps. Existing local files are read from the original disk directory. [Cloudflare R2 S3 setup](https://developers.cloudflare.com/r2/get-started/s3/)

Configure the bucket's CORS policy with the actual app origin. Use the local origin below for testing the local preview with R2. [Cloudflare R2 CORS configuration](https://developers.cloudflare.com/r2/buckets/cors/)

```json
[
  {
    "AllowedOrigins": ["http://127.0.0.1:3000"],
    "AllowedMethods": ["PUT", "GET", "HEAD"],
    "AllowedHeaders": ["content-type"],
    "ExposeHeaders": ["ETag"]
  }
]
```

Run `cargo test -p backend` to check folder access and quota reservation.
