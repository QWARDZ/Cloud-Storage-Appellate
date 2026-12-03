use std::{io, path::PathBuf, sync::Arc, time::Duration};

use app::document_api::{
    is_zip, part_count, DocumentAction, DocumentInfo, DocumentResponse, PendingUpload, UploadFile,
    WorkspaceInfo, MAX_DOCUMENTS, MAX_FILE_BYTES, PART_BYTES,
};
use axum::{
    body::{to_bytes, Body},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use axum_extra::extract::cookie::CookieJar;
use sqlx::{Sqlite, SqliteConnection, Transaction};
use tokio::{
    fs,
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::Mutex,
};
use tokio_util::io::ReaderStream;

use crate::{
    access::{check_team, check_team_header, now, require_folder, AccessState, ApiError},
    r2::R2,
    zip_dates,
};

const UPLOAD_LIFETIME: i64 = 24 * 60 * 60;

#[derive(Clone)]
pub(crate) struct DocumentState {
    access: AccessState,
    storage: Arc<Storage>,
}

struct Storage {
    root: PathBuf,
    r2: Option<R2>,
    // ponytail: coordinate writes in one service. Move this lock to individual uploads if needed.
    writes: Mutex<()>,
}

impl DocumentState {
    pub(crate) fn new(access: AccessState, root: PathBuf, r2: Option<R2>) -> Self {
        Self {
            access,
            storage: Arc::new(Storage {
                root,
                r2,
                writes: Mutex::new(()),
            }),
        }
    }

    fn r2(&self) -> Result<&R2, ApiError> {
        self.storage.r2.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cloud storage is unavailable.",
            )
        })
    }
}

#[derive(sqlx::FromRow)]
struct Upload {
    id: String,
    target: Option<String>,
    target_revision: Option<i64>,
    name: String,
    name_key: String,
    size: i64,
    media_type: String,
    fingerprint: String,
    storage: String,
    multipart_id: Option<String>,
    status: String,
    expires_at: i64,
}

impl Upload {
    fn pending(&self) -> Result<(), ApiError> {
        if self.status != "pending" || self.expires_at <= now() {
            return Err(conflict(
                "This upload has ended. Select the file to start again.",
            ));
        }
        Ok(())
    }

    fn part_size(&self, number: u32) -> Result<u64, ApiError> {
        let size = self.size as u64;
        if number == 0 || number > part_count(size) {
            return Err(bad_request("That part number is outside the upload."));
        }
        Ok((size - (u64::from(number) - 1) * PART_BYTES).min(PART_BYTES))
    }

    fn multipart_id(&self) -> Result<&str, ApiError> {
        self.multipart_id
            .as_deref()
            .ok_or_else(|| conflict("Resume the upload to prepare storage."))
    }
}

pub(crate) fn router(state: DocumentState) -> Router {
    let cleanup_state = state.clone();
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(15 * 60));
        loop {
            timer.tick().await;
            if let Err(err) = cleanup(&cleanup_state).await {
                log::warn!("Upload cleanup will retry: {err:?}");
            }
        }
    });
    Router::new()
        .route(
            "/api/folder/{member_id}/documents",
            post(action).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/folder/{member_id}/uploads/{id}/parts/{number}",
            put(put_part),
        )
        .route(
            "/api/folder/{member_id}/documents/{id}/download",
            get(download_document),
        )
        .with_state(state)
}

async fn action(
    State(state): State<DocumentState>,
    Path(member_id): Path<String>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(action): Json<DocumentAction>,
) -> Result<Response, ApiError> {
    check_team_header(&state.access, &headers)?;
    let response =
        match action {
            DocumentAction::List => DocumentResponse::Workspace {
                workspace: list(&state, &jar, &member_id).await?,
            },
            DocumentAction::Start {
                file,
                target,
                resume,
            } => start(&state, &jar, &member_id, file, target, resume).await?,
            DocumentAction::SignPart { upload_id, number } => {
                let mut connection = state.access.db.acquire().await?;
                require_folder(&mut connection, &state.access, &jar, &member_id).await?;
                let upload = find_upload(&mut connection, &member_id, &upload_id).await?;
                upload.pending()?;
                let size = upload.part_size(number)?;
                let direct = upload.storage == "r2";
                let url = if direct {
                    state.r2()?.sign_part(
                        &object_name(&upload.id),
                        upload.multipart_id()?,
                        number as u16,
                        size,
                    )
                } else {
                    format!("/api/folder/{member_id}/uploads/{upload_id}/parts/{number}")
                };
                DocumentResponse::Part { url, direct }
            }
            DocumentAction::Finish { upload_id } => {
                finish(&state, &jar, &member_id, &upload_id).await?;
                DocumentResponse::Done
            }
            DocumentAction::Cancel { upload_id } => {
                cancel(&state, &jar, &member_id, &upload_id).await?;
                DocumentResponse::Done
            }
            DocumentAction::Download {
                document_id,
                zip_timezone_offset,
            } => {
                let mut connection = state.access.db.acquire().await?;
                require_folder(&mut connection, &state.access, &jar, &member_id).await?;
                let doc = downloadable(&mut connection, &member_id, &document_id).await?;
                let url = if doc.storage == "r2" && zip_timezone_offset.is_none() {
                    state
                        .r2()?
                        .download(&object_name(&doc.object_key), disposition(&doc.name))
                } else {
                    let team_key = hex::encode(state.access.team_key);
                    let url = format!(
                        "/api/folder/{member_id}/documents/{document_id}/download?team={team_key}"
                    );
                    if let Some(offset) = zip_timezone_offset {
                        if !is_zip(&doc.name) {
                            return Err(bad_request("Choose a ZIP to update its dates."));
                        }
                        zip_dates::offset(offset)?;
                        format!("{url}&zip_timezone_offset={offset}")
                    } else {
                        url
                    }
                };
                DocumentResponse::Download { url }
            }
            DocumentAction::Rename { document_id, name } => {
                let (name, name_key) = file_name(&name)?;
                let mut tx = start_write(&state, &jar, &member_id).await?;
                let updated = sqlx::query(
                    "UPDATE documents SET name = ?, name_key = ?, updated_at = ?
                 WHERE member_id = ? AND id = ? AND trashed_at IS NULL",
                )
                .bind(name)
                .bind(name_key)
                .bind(now())
                .bind(&member_id)
                .bind(document_id)
                .execute(&mut *tx)
                .await
                .map_err(name_conflict)?;
                if updated.rows_affected() != 1 {
                    return Err(missing("Document is unavailable."));
                }
                tx.commit().await?;
                DocumentResponse::Done
            }
            DocumentAction::Trash { document_id } => {
                let mut tx = start_write(&state, &jar, &member_id).await?;
                let timestamp = now();
                let updated = sqlx::query(
                    "UPDATE documents SET trashed_at = ?, updated_at = ?, revision = revision + 1
                 WHERE member_id = ? AND id = ? AND trashed_at IS NULL",
                )
                .bind(timestamp)
                .bind(timestamp)
                .bind(&member_id)
                .bind(document_id)
                .execute(&mut *tx)
                .await?;
                if updated.rows_affected() != 1 {
                    return Err(missing("Document is unavailable."));
                }
                tx.commit().await?;
                DocumentResponse::Done
            }
            DocumentAction::Restore { document_id } => {
                let mut tx = start_write(&state, &jar, &member_id).await?;
                room_for_document(&mut tx, &member_id).await?;
                let updated = sqlx::query(
                "UPDATE documents SET trashed_at = NULL, updated_at = ?, revision = revision + 1
                 WHERE member_id = ? AND id = ? AND trashed_at IS NOT NULL",
            )
                .bind(now()).bind(&member_id).bind(document_id)
                .execute(&mut *tx).await.map_err(name_conflict)?;
                if updated.rows_affected() != 1 {
                    return Err(missing("Document is unavailable."));
                }
                tx.commit().await?;
                DocumentResponse::Done
            }
        };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response())
}

async fn list(
    state: &DocumentState,
    jar: &CookieJar,
    member_id: &str,
) -> Result<WorkspaceInfo, ApiError> {
    let mut tx = state.access.db.begin().await?;
    let folder = require_folder(&mut tx, &state.access, jar, member_id).await?;
    let documents = sqlx::query_as::<_, (String, String, i64, i64, Option<i64>)>(
        "SELECT id, name, size, updated_at, trashed_at FROM documents
         WHERE member_id = ? ORDER BY updated_at DESC, name_key, id",
    )
    .bind(member_id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|(id, name, size, updated_at, trashed_at)| DocumentInfo {
        id,
        name,
        size,
        updated_at,
        trashed_at,
    })
    .collect();
    let pending = sqlx::query_as::<_, (String, String, Option<String>, i64)>(
        "SELECT id, name, target, size FROM uploads
         WHERE member_id = ? AND status = 'pending' AND expires_at > ? ORDER BY expires_at, id",
    )
    .bind(member_id)
    .bind(now())
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|(id, name, target, size)| PendingUpload {
        id,
        name,
        target,
        size,
    })
    .collect();
    tx.commit().await?;
    Ok(WorkspaceInfo {
        folder,
        documents,
        pending,
    })
}

async fn start_write(
    state: &DocumentState,
    jar: &CookieJar,
    member_id: &str,
) -> Result<Transaction<'static, Sqlite>, ApiError> {
    let mut tx = state.access.db.begin_with("BEGIN IMMEDIATE").await?;
    require_folder(&mut tx, &state.access, jar, member_id).await?;
    Ok(tx)
}

async fn room_for_document(tx: &mut SqliteConnection, member_id: &str) -> Result<(), ApiError> {
    let used: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM documents WHERE member_id = ? AND trashed_at IS NULL)
              + (SELECT COUNT(*) FROM uploads
                 WHERE member_id = ? AND target IS NULL AND status = 'pending' AND expires_at > ?)",
    )
    .bind(member_id)
    .bind(member_id)
    .bind(now())
    .fetch_one(tx)
    .await?;
    if used >= MAX_DOCUMENTS {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "This folder has reached its {MAX_DOCUMENTS}-document limit, including pending uploads."
            ),
        ));
    }
    Ok(())
}

async fn start(
    state: &DocumentState,
    jar: &CookieJar,
    member_id: &str,
    file: UploadFile,
    target: Option<String>,
    resume: Option<String>,
) -> Result<DocumentResponse, ApiError> {
    let (name, name_key) = file_name(&file.name)?;
    if file.size > MAX_FILE_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The file limit is 1 GB.",
        ));
    }
    if file.fingerprint.len() != 64
        || !file
            .fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(bad_request("Select the file again."));
    }
    let _gate = state.storage.writes.lock().await;
    let mut tx = start_write(state, jar, member_id).await?;
    let upload = if let Some(id) = resume {
        let upload = find_upload(&mut tx, member_id, &id).await?;
        if upload.size as u64 != file.size
            || upload.fingerprint != file.fingerprint
            || upload.target != target
        {
            return Err(conflict("Select the original file to resume this upload."));
        }
        upload
    } else {
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT id FROM uploads WHERE member_id = ? AND target IS ? AND name_key = ?
             AND size = ? AND fingerprint = ? AND status = 'pending' AND expires_at > ? LIMIT 1",
        )
        .bind(member_id)
        .bind(&target)
        .bind(&name_key)
        .bind(file.size as i64)
        .bind(&file.fingerprint)
        .bind(now())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = existing {
            find_upload(&mut tx, member_id, &id).await?
        } else {
            let revision = if let Some(target) = &target {
                Some(sqlx::query_scalar::<_, i64>(
                    "SELECT revision FROM documents WHERE member_id = ? AND id = ? AND trashed_at IS NULL",
                ).bind(member_id).bind(target).fetch_optional(&mut *tx).await?
                    .ok_or_else(|| missing("Document is unavailable."))?)
            } else {
                room_for_document(&mut tx, member_id).await?;
                let used: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM documents
                         WHERE member_id = ? AND name_key = ? AND trashed_at IS NULL
                         UNION ALL SELECT 1 FROM uploads WHERE member_id = ? AND name_key = ?
                         AND target IS NULL AND status = 'pending' AND expires_at > ?)",
                )
                .bind(member_id)
                .bind(&name_key)
                .bind(member_id)
                .bind(&name_key)
                .bind(now())
                .fetch_one(&mut *tx)
                .await?;
                if used {
                    return Err(conflict(
                        "A document or pending upload already uses that name.",
                    ));
                }
                None
            };
            let mut token = [0; 16];
            getrandom::fill(&mut token).map_err(ApiError::internal)?;
            let id = hex::encode(token);
            let storage = if state.storage.r2.is_some() {
                "r2"
            } else {
                "disk"
            };
            let media_type = if file.media_type.is_empty()
                || file.media_type.len() > 200
                || !file.media_type.bytes().all(|b| b.is_ascii_graphic())
            {
                "application/octet-stream"
            } else {
                &file.media_type
            };
            sqlx::query(
                "INSERT INTO uploads
                 (id, member_id, target, target_revision, name, name_key, size, media_type, fingerprint, storage, expires_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
                .bind(&id).bind(member_id).bind(target).bind(revision).bind(name).bind(name_key)
                .bind(file.size as i64).bind(media_type).bind(&file.fingerprint).bind(storage)
                .bind(now() + UPLOAD_LIFETIME).execute(&mut *tx).await?;
            find_upload(&mut tx, member_id, &id).await?
        }
    };
    tx.commit().await?;
    if upload.status == "published" {
        return Ok(DocumentResponse::Upload {
            id: upload.id,
            completed: Vec::new(),
            published: true,
        });
    }
    upload.pending()?;
    let completed = completed_parts(state, &upload).await?;
    Ok(DocumentResponse::Upload {
        id: upload.id,
        completed,
        published: false,
    })
}

async fn find_upload(
    tx: &mut SqliteConnection,
    member_id: &str,
    id: &str,
) -> Result<Upload, ApiError> {
    sqlx::query_as::<_, Upload>("SELECT * FROM uploads WHERE member_id = ? AND id = ?")
        .bind(member_id)
        .bind(id)
        .fetch_optional(tx)
        .await?
        .ok_or_else(|| missing("Upload is unavailable."))
}

async fn completed_parts(state: &DocumentState, upload: &Upload) -> Result<Vec<u32>, ApiError> {
    if upload.storage == "disk" {
        return disk_parts(state, &upload.id).await;
    }
    let r2 = state.r2()?;
    let key = object_name(&upload.id);
    let Some(multipart_id) = &upload.multipart_id else {
        let multipart_id = r2.create(&key, &disposition(&upload.name)).await?;
        sqlx::query("UPDATE uploads SET multipart_id = ? WHERE id = ?")
            .bind(multipart_id)
            .bind(&upload.id)
            .execute(&state.access.db)
            .await?;
        return Ok(Vec::new());
    };
    if r2.size(&key).await? == Some(upload.size as u64) {
        return Ok((1..=part_count(upload.size as u64)).collect());
    }
    let parts = r2.parts(&key, multipart_id).await?;
    Ok(parts
        .parts
        .into_iter()
        .filter(|part| upload.part_size(u32::from(part.number)).ok() == Some(part.size))
        .map(|part| u32::from(part.number))
        .collect())
}

async fn disk_parts(state: &DocumentState, id: &str) -> Result<Vec<u32>, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT number FROM upload_parts WHERE upload_id = ? ORDER BY number")
            .bind(id)
            .fetch_all(&state.access.db)
            .await?,
    )
}

async fn put_part(
    State(state): State<DocumentState>,
    Path((member_id, id, number)): Path<(String, String, u32)>,
    jar: CookieJar,
    request: Request,
) -> Result<StatusCode, ApiError> {
    check_team_header(&state.access, request.headers())?;
    let size = {
        let mut connection = state.access.db.acquire().await?;
        require_folder(&mut connection, &state.access, &jar, &member_id).await?;
        let upload = find_upload(&mut connection, &member_id, &id).await?;
        upload.pending()?;
        if upload.storage != "disk" {
            return Err(bad_request("Request a storage URL for this upload."));
        }
        upload.part_size(number)? as usize
    };
    let bytes = to_bytes(request.into_body(), size)
        .await
        .map_err(|_| bad_request("The upload part was interrupted or has the wrong size."))?;
    if bytes.len() != size {
        return Err(bad_request("The upload part has the wrong size."));
    }
    let _gate = state.storage.writes.lock().await;
    let mut connection = state.access.db.acquire().await?;
    require_folder(&mut connection, &state.access, &jar, &member_id).await?;
    find_upload(&mut connection, &member_id, &id)
        .await?
        .pending()?;
    let saved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM upload_parts WHERE upload_id = ? AND number = ?)",
    )
    .bind(&id)
    .bind(number)
    .fetch_one(&mut *connection)
    .await?;
    if !saved {
        let mut disk_file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(state.storage.root.join(&id))
            .await
            .map_err(ApiError::internal)?;
        disk_file
            .seek(io::SeekFrom::Start((u64::from(number) - 1) * PART_BYTES))
            .await
            .map_err(ApiError::internal)?;
        disk_file
            .write_all(&bytes)
            .await
            .map_err(ApiError::internal)?;
        disk_file.sync_data().await.map_err(ApiError::internal)?;
        sqlx::query("INSERT INTO upload_parts (upload_id, number) VALUES (?, ?)")
            .bind(id)
            .bind(number)
            .execute(&mut *connection)
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn finish(
    state: &DocumentState,
    jar: &CookieJar,
    member_id: &str,
    id: &str,
) -> Result<(), ApiError> {
    let _gate = state.storage.writes.lock().await;
    let upload = {
        let mut connection = state.access.db.acquire().await?;
        require_folder(&mut connection, &state.access, jar, member_id).await?;
        find_upload(&mut connection, member_id, id).await?
    };
    if upload.status == "published" {
        return Ok(());
    }
    upload.pending()?;
    let expected = part_count(upload.size as u64);
    if upload.storage == "r2" {
        let r2 = state.r2()?;
        let key = object_name(id);
        let size = r2.size(&key).await?;
        if size.is_none() {
            let multipart_id = upload.multipart_id()?;
            let mut parts = r2.parts(&key, multipart_id).await?.parts;
            parts.sort_by_key(|part| part.number);
            if parts.len() != expected as usize
                || parts.iter().enumerate().any(|(index, part)| {
                    u32::from(part.number) != index as u32 + 1
                        || upload.part_size(u32::from(part.number)).ok() != Some(part.size)
                })
            {
                return Err(incomplete());
            }
            r2.complete(
                &key,
                multipart_id,
                parts.iter().map(|part| part.etag.as_str()),
            )
            .await?;
        }
        if r2.size(&key).await? != Some(upload.size as u64) {
            return Err(incomplete());
        }
    } else {
        let parts = disk_parts(state, id).await?;
        if parts.into_iter().ne(1..=expected) {
            return Err(incomplete());
        }
        let file = fs::metadata(state.storage.root.join(id))
            .await
            .map_err(ApiError::internal)?;
        if file.len() != upload.size as u64 {
            return Err(incomplete());
        }
    }

    let mut tx = start_write(state, jar, member_id).await?;
    upload.pending()?;
    let timestamp = now();
    if let Some(target) = &upload.target {
        let updated = sqlx::query(
            "UPDATE documents SET object_key = ?, storage = ?, size = ?, media_type = ?,
                                  revision = revision + 1, updated_at = ?
             WHERE member_id = ? AND id = ? AND revision = ? AND trashed_at IS NULL",
        )
        .bind(id)
        .bind(&upload.storage)
        .bind(upload.size)
        .bind(&upload.media_type)
        .bind(timestamp)
        .bind(member_id)
        .bind(target)
        .bind(upload.target_revision)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(conflict(
                "The original document changed. Cancel this upload and replace the current copy.",
            ));
        }
    } else {
        sqlx::query(
            "INSERT INTO documents (id, member_id, name, name_key, object_key, storage, size, media_type, uploaded_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
            .bind(id).bind(member_id).bind(&upload.name).bind(&upload.name_key).bind(id)
            .bind(&upload.storage).bind(upload.size).bind(&upload.media_type).bind(timestamp).bind(timestamp)
            .execute(&mut *tx).await.map_err(name_conflict)?;
    }
    sqlx::query("UPDATE uploads SET status = 'published' WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM upload_parts WHERE upload_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn cancel(
    state: &DocumentState,
    jar: &CookieJar,
    member_id: &str,
    id: &str,
) -> Result<(), ApiError> {
    let _gate = state.storage.writes.lock().await;
    let mut tx = start_write(state, jar, member_id).await?;
    let upload = find_upload(&mut tx, member_id, id).await?;
    if upload.status == "published" {
        return Err(conflict("This upload has already finished."));
    }
    sqlx::query("UPDATE uploads SET status = 'discarded' WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if let Err(error) = discard(state, &upload).await {
        log::warn!("Canceled upload cleanup will retry: {error:?}");
    }
    Ok(())
}

async fn cleanup(state: &DocumentState) -> Result<(), ApiError> {
    let _gate = state.storage.writes.lock().await;
    let expired = sqlx::query_as::<_, Upload>(
        "SELECT * FROM uploads WHERE status = 'discarded' OR (status = 'pending' AND expires_at <= ?)",
    ).bind(now()).fetch_all(&state.access.db).await?;
    for upload in expired {
        if let Err(error) = discard(state, &upload).await {
            log::warn!("Expired upload cleanup will retry: {error:?}");
        }
    }
    Ok(())
}

async fn discard(state: &DocumentState, upload: &Upload) -> Result<(), ApiError> {
    if upload.storage == "r2" {
        state
            .r2()?
            .discard(&object_name(&upload.id), upload.multipart_id.as_deref())
            .await?;
    } else if let Err(error) = fs::remove_file(state.storage.root.join(&upload.id)).await {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(ApiError::internal(error));
        }
    }
    sqlx::query("DELETE FROM uploads WHERE id = ?")
        .bind(&upload.id)
        .execute(&state.access.db)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Download {
    name: String,
    storage: String,
    object_key: String,
    size: i64,
}

async fn downloadable(
    tx: &mut SqliteConnection,
    member_id: &str,
    id: &str,
) -> Result<Download, ApiError> {
    sqlx::query_as::<_, Download>(
        "SELECT name, storage, object_key, size FROM documents
         WHERE member_id = ? AND id = ? AND trashed_at IS NULL",
    )
    .bind(member_id)
    .bind(id)
    .fetch_optional(tx)
    .await?
    .ok_or_else(|| missing("Document is unavailable."))
}

async fn download_document(
    State(state): State<DocumentState>,
    Path((member_id, id)): Path<(String, String)>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    jar: CookieJar,
) -> Result<Response, ApiError> {
    check_team(
        &state.access,
        query.get("team").map(String::as_bytes).unwrap_or_default(),
    )?;
    let doc = {
        let mut connection = state.access.db.acquire().await?;
        require_folder(&mut connection, &state.access, &jar, &member_id).await?;
        downloadable(&mut connection, &member_id, &id).await?
    };
    let (body, content_type) = if let Some(minutes) = query.get("zip_timezone_offset") {
        if !is_zip(&doc.name) {
            return Err(bad_request("Choose a ZIP to update its dates."));
        }
        let minutes = minutes
            .parse()
            .map_err(|_| bad_request("Invalid browser time zone."))?;
        let offset = zip_dates::offset(minutes)?;
        let size = doc.size as u64;
        let file = if doc.storage == "r2" {
            let root = state.storage.root.clone();
            let temp = tokio::task::spawn_blocking(move || tempfile::tempfile_in(root))
                .await
                .map_err(ApiError::internal)?
                .map_err(ApiError::internal)?;
            let mut file = fs::File::from_std(temp);
            state
                .r2()?
                .download_to(&object_name(&doc.object_key), &mut file, size)
                .await?;
            file.seek(io::SeekFrom::Start(0))
                .await
                .map_err(ApiError::internal)?;
            file
        } else {
            fs::File::open(state.storage.root.join(&doc.object_key))
                .await
                .map_err(ApiError::internal)?
        };
        let body = zip_dates::download(file, size, offset).await?;
        let mut connection = state.access.db.acquire().await?;
        require_folder(&mut connection, &state.access, &jar, &member_id).await?;
        (body, "application/zip")
    } else {
        if doc.storage != "disk" {
            return Err(missing("Request a download from the folder."));
        }
        let file = fs::File::open(state.storage.root.join(&doc.object_key))
            .await
            .map_err(ApiError::internal)?;
        (
            Body::from_stream(ReaderStream::new(file)),
            "application/octet-stream",
        )
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (header::CONTENT_DISPOSITION, disposition(&doc.name)),
            (header::CONTENT_LENGTH, doc.size.to_string()),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        body,
    )
        .into_response())
}

fn object_name(id: &str) -> String {
    format!("bpm/{id}")
}

fn file_name(name: &str) -> Result<(String, String), ApiError> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 255
        || name.ends_with('.')
        || name
            .chars()
            .any(|c| c.is_control() || "/\\:\"*?<>|".contains(c))
    {
        return Err(bad_request("Enter a valid file name up to 255 bytes."));
    }
    Ok((name.to_string(), name.to_lowercase()))
}

fn disposition(name: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    format!("attachment; filename*=UTF-8''{encoded}")
}

fn name_conflict(error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|db| db.is_unique_violation())
    {
        conflict("A document with that name is already in this folder.")
    } else {
        error.into()
    }
}

fn bad_request(message: &str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, message)
}

fn missing(message: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, message)
}

fn conflict(message: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, message)
}

fn incomplete() -> ApiError {
    conflict("Some parts did not verify. Resume the upload to finish it.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum_extra::extract::cookie::Cookie;
    use sha2::{Digest, Sha256};
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn concurrent_uploads_reserve_the_last_slot_and_allow_replacement() {
        let member_id = "carl-nathaniel-onang";
        let team_key = [17; 32];
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::access::MIGRATIONS.run(&db).await.unwrap();
        sqlx::query("UPDATE members SET pin_hash = 'test-pin-hash' WHERE id = ?")
            .bind(member_id)
            .execute(&db)
            .await
            .unwrap();
        let session = "test-folder-session";
        let mut hash = Sha256::new();
        hash.update(team_key);
        hash.update(session.as_bytes());
        sqlx::query(
            "INSERT INTO folder_sessions (token_hash, member_id, expires_at) VALUES (?, ?, ?)",
        )
        .bind(hash.finalize().as_slice())
        .bind(member_id)
        .bind(now() + 180)
        .execute(&db)
        .await
        .unwrap();
        let existing_documents = MAX_DOCUMENTS - 1;
        sqlx::query(
            "WITH RECURSIVE rows(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM rows WHERE n < ?)
             INSERT INTO documents (id, member_id, name, name_key, object_key, storage, size, media_type, uploaded_at, updated_at)
             SELECT CAST(n AS TEXT), ?, n || '.txt', n || '.txt', 'test-' || n, 'disk', 1, 'text/plain', 0, 0 FROM rows",
        )
        .bind(existing_documents)
        .bind(member_id)
        .execute(&db)
        .await
        .unwrap();
        let state = DocumentState::new(
            AccessState {
                db,
                team_key,
                pin_secret: [23; 32],
                secure_cookie: false,
            },
            PathBuf::new(),
            None,
        );
        let jar = CookieJar::new().add(Cookie::new("bpm_folder", session));
        let file = |name: &str| UploadFile {
            name: name.to_string(),
            size: 1,
            media_type: "text/plain".to_string(),
            fingerprint: "42".repeat(32),
        };
        let (first, second) = tokio::join!(
            start(&state, &jar, member_id, file("new-a.txt"), None, None),
            start(&state, &jar, member_id, file("new-b.txt"), None, None),
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let rejected = first.err().or_else(|| second.err()).unwrap();
        assert_eq!(rejected.into_response().status(), StatusCode::CONFLICT);
        assert!(start(
            &state,
            &jar,
            member_id,
            file("updated.txt"),
            Some("1".into()),
            None
        )
        .await
        .is_ok());
        let folder = list(&state, &jar, member_id).await.unwrap();
        assert_eq!(folder.documents.len() as i64, existing_documents);
        assert_eq!(
            folder
                .pending
                .iter()
                .filter(|upload| upload.target.is_none())
                .count(),
            1
        );
        assert!(list(&state, &jar, "arian-rashmil-santiago").await.is_err());
    }
}
