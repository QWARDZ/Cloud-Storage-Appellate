# BPM Appellete

## Project goal

Build a browser workspace where team members use a shared link to upload, download, and manage documents in individual PIN-protected folders without creating accounts. Future work includes optional OpenAI and Google AI tools that can read, edit, and create files within an unlocked folder.

## Project rules

- Keep the Rust frontend in `frontend/` with Leptos and the Rust backend in `backend/` with Axum. Store metadata in SQLite. Use disk storage for the local pilot and private Cloudflare R2 for cloud files.
- Open the shared link directly to the team folder dashboard. Search treats casing and extra spaces as equivalent. On first use, enter `1234`, then set and confirm a PIN of exactly six digits. Later visits use the saved PIN. Unlocking opens only that folder. **Lock folder** ends the session and returns to the dashboard.
- Check the folder session on the server for every document action and before issuing temporary storage links. Keep salted Argon2id PIN hashes, failed-attempt limits, storage credentials, and signing keys on the server. Keep local secrets, runtime data, and build output out of Git.
- Enforce 1,000 active documents per folder and a maximum of 1,000,000,000 bytes per file. Pending new uploads reserve a slot. Replacements use the current slot and publish after verification. Restore a file from Trash when the folder has room and the name is available.
- For ZIP downloads, set the archive entries' modification dates to the download time in the browser's time zone. Offer **Download original ZIP** for the exact uploaded archive.
- Keep project tools, builds, and local data on **D:**, including the WSL distribution and any WSL swap. The GitHub repository uses SHA-256.

## Engineering standards

Work as a senior software engineer specializing in Rust, Leptos, and Axum. Build BPM Appellete as a deployable application with a clear user experience and secure data access.

- **Rust.** Follow framework conventions. Use typed interfaces, actionable errors, and asynchronous I/O for network and storage operations.
- **System design.** Map the user flow, component responsibilities, and data flow before implementation. Account for interrupted, repeated, and concurrent requests when they can affect stored state.
- **Frontend design.** Build responsive, accessible screens with clear primary actions and keyboard navigation. Design the loading, empty, error, and success states along with the main flow.
- **Security.** Identify where data crosses trust boundaries. Validate external input, give integrations the minimum permissions they need, and check failure paths for exposure of private data or credentials.
- **Deployment.** Plan reproducible builds and startup. Document configuration, migrations, and persistent storage. Verify that the service starts and that key workflows pass with settings representative of deployment before calling a release ready.

## Development workflow

Always use the `ponytail` skill when planning, implementing, or reviewing project changes. Reuse existing code and prefer built-in features before adding dependencies.

For frontend design and styling in Leptos, also use the `frontend-design` skill in `.agents/skills/frontend-design/`. It is provided under the Apache 2.0 license. [Anthropic frontend-design skill](https://github.com/anthropics/skills/tree/6e83444ffacecd38b93d1be8381967de84a427f6/skills/frontend-design)

Follow these steps for every addition, behavior change, or integration.

1. Write and share a short plan before editing the implementation. Include the intended behavior, the parts of the project it affects, and how to verify it. For a new dependency or service, explain its purpose, interface, permissions, configuration, and failure handling.
2. Add or update the project documentation before coding. Keep plans, setup guides, and feature notes in `docs/` and link them from the [documentation index](docs/README.md).
3. Implement the plan, run the planned checks, and update the documentation to match the verified behavior before finishing.
