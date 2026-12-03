use std::time::{SystemTime, UNIX_EPOCH};

use app::folder_api::{
    FolderAction, FolderError, FolderResponse, FolderView, MemberFolder, TEAM_HEADER,
};
use argon2::{
    password_hash::{phc::PasswordHash, Error as PasswordError, PasswordHasher, PasswordVerifier},
    Algorithm, Argon2, Params, Version,
};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use subtle::ConstantTimeEq;

pub(crate) static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!();

const COOKIE_NAME: &str = "bpm_folder";
const API_PATH: &str = "/api/folder";
const STARTER_PIN: &str = "1234";
const PAUSE_SECONDS: i64 = 30;
const SESSION_SECONDS: i64 = 30 * 60;
const SETUP_SECONDS: i64 = 5 * 60;

#[derive(Clone)]
pub(crate) struct AccessState {
    pub(crate) db: SqlitePool,
    pub(crate) pin_secret: [u8; 32],
    pub(crate) team_key: [u8; 32],
    pub(crate) secure_cookie: bool,
}

#[derive(sqlx::FromRow)]
struct Member {
    id: String,
    full_name: String,
    pin_hash: Option<String>,
    failed_attempts: i64,
    next_allowed_attempt: i64,
}

impl Member {
    fn folder(self) -> MemberFolder {
        MemberFolder {
            member_id: self.id,
            display_name: self.full_name,
        }
    }
}

pub(crate) fn router(state: AccessState) -> Router {
    Router::new()
        .route(API_PATH, post(folder_access))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(state)
}

async fn folder_access(
    State(state): State<AccessState>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(action): Json<FolderAction>,
) -> Result<Response, ApiError> {
    check_team_header(&state, &headers)?;

    let folders = sqlx::query_as::<_, (String, String)>(
        "SELECT id, full_name FROM members WHERE roster_active = 1 ORDER BY rowid",
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|(member_id, display_name)| MemberFolder {
        member_id,
        display_name,
    })
    .collect();
    let (jar, view) = match action {
        FolderAction::Current => {
            let mut connection = state.db.acquire().await?;
            let view = match current_session(&mut connection, &state, &jar).await? {
                Some((folder, true)) => FolderView::SetPin { folder },
                Some((folder, false)) => FolderView::Open { folder },
                None => FolderView::Dashboard,
            };
            (jar, view)
        }
        FolderAction::Select { member_id } => {
            let mut connection = state.db.acquire().await?;
            let member = find_member(&mut connection, &member_id).await?;
            let view = FolderView::EnterPin {
                starter: member.pin_hash.is_none(),
                folder: member.folder(),
            };
            revoke_session(&mut connection, &state, &jar, now()).await?;
            (jar.remove(session_cookie(&state, String::new())), view)
        }
        FolderAction::Setup { pin, confirmation } => setup(&state, jar, pin, &confirmation).await?,
        FolderAction::Unlock { member_id, pin } => unlock(&state, jar, &member_id, pin).await?,
        FolderAction::Lock => {
            let mut connection = state.db.acquire().await?;
            revoke_session(&mut connection, &state, &jar, now()).await?;
            (
                jar.remove(session_cookie(&state, String::new())),
                FolderView::Dashboard,
            )
        }
    };

    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        jar,
        Json(FolderResponse { folders, view }),
    )
        .into_response())
}

pub(crate) fn check_team_header(state: &AccessState, headers: &HeaderMap) -> Result<(), ApiError> {
    check_team(
        state,
        headers
            .get(TEAM_HEADER)
            .map(HeaderValue::as_bytes)
            .unwrap_or_default(),
    )
}

pub(crate) fn check_team(state: &AccessState, key: &[u8]) -> Result<(), ApiError> {
    let mut supplied = [0; 32];
    if hex::decode_to_slice(key, &mut supplied).is_err()
        || !bool::from(supplied.ct_eq(&state.team_key))
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Open the current team link to access your folder.",
        ));
    }
    Ok(())
}

pub(crate) async fn require_folder(
    connection: &mut SqliteConnection,
    state: &AccessState,
    jar: &CookieJar,
    member_id: &str,
) -> Result<MemberFolder, ApiError> {
    if let Some((folder, false)) = current_session(connection, state, jar).await? {
        if folder.member_id == member_id {
            return Ok(folder);
        }
    }
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "Unlock this folder to continue.",
    ))
}

async fn setup(
    state: &AccessState,
    jar: CookieJar,
    pin: String,
    confirmation: &str,
) -> Result<(CookieJar, FolderView), ApiError> {
    validate_pin(&pin, 6)?;
    if pin != confirmation {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "The PINs need to match.",
        ));
    }

    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let Some((folder, true)) = current_session(&mut tx, state, &jar).await? else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Select the folder and confirm its PIN again.",
        ));
    };
    let secret = state.pin_secret;
    let hash = tokio::task::spawn_blocking(move || {
        argon2(&secret)?
            .hash_password(pin.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(ApiError::internal)
    })
    .await
    .map_err(ApiError::internal)??;

    let updated = sqlx::query(
        "UPDATE members SET pin_hash = ?, failed_attempts = 0, next_allowed_attempt = 0
         WHERE id = ? AND pin_hash IS NULL",
    )
    .bind(hash)
    .bind(&folder.member_id)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ApiError::already_set());
    }
    sqlx::query(
        "UPDATE folder_sessions SET locked_at = ?
         WHERE member_id = ? AND setup_pending = 1 AND locked_at IS NULL",
    )
    .bind(now())
    .bind(&folder.member_id)
    .execute(&mut *tx)
    .await?;
    let jar = start_session(&mut tx, state, jar, &folder.member_id, false).await?;
    tx.commit().await?;
    Ok((jar, FolderView::Open { folder }))
}

async fn unlock(
    state: &AccessState,
    jar: CookieJar,
    member_id: &str,
    pin: String,
) -> Result<(CookieJar, FolderView), ApiError> {
    // ponytail: one SQLite write lock orders PIN attempts during the local pilot.
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let member = find_member(&mut tx, member_id).await?;
    let remaining = member.next_allowed_attempt - now();
    if remaining > 0 {
        return Err(ApiError::paused(remaining));
    }
    let starter = member.pin_hash.is_none();
    let valid = if let Some(encoded) = member.pin_hash.clone() {
        if pin.len() == 4 {
            return Err(ApiError::already_set());
        }
        validate_pin(&pin, 6)?;
        let secret = state.pin_secret;
        tokio::task::spawn_blocking(move || {
            let parsed = PasswordHash::new(&encoded).map_err(ApiError::internal)?;
            match argon2(&secret)?.verify_password(pin.as_bytes(), &parsed) {
                Ok(()) => Ok(true),
                Err(PasswordError::PasswordInvalid) => Ok(false),
                Err(error) => Err(ApiError::internal(error)),
            }
        })
        .await
        .map_err(ApiError::internal)??
    } else {
        validate_pin(&pin, 4)?;
        bool::from(pin.as_bytes().ct_eq(STARTER_PIN.as_bytes()))
    };

    if !valid {
        let failures = member.failed_attempts + 1;
        let pause = if failures == 3 { PAUSE_SECONDS } else { 0 };
        sqlx::query(
            "UPDATE members SET failed_attempts = ?, next_allowed_attempt = ? WHERE id = ?",
        )
        .bind(if pause > 0 { 0 } else { failures })
        .bind(if pause > 0 { now() + pause } else { 0 })
        .bind(&member.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(if pause > 0 {
            ApiError::paused(pause)
        } else {
            ApiError::new(StatusCode::UNAUTHORIZED, "Incorrect PIN. Try again.")
        });
    }

    sqlx::query("UPDATE members SET failed_attempts = 0, next_allowed_attempt = 0 WHERE id = ?")
        .bind(&member.id)
        .execute(&mut *tx)
        .await?;
    let jar = start_session(&mut tx, state, jar, &member.id, starter).await?;
    tx.commit().await?;
    let folder = member.folder();
    let view = if starter {
        FolderView::SetPin { folder }
    } else {
        FolderView::Open { folder }
    };
    Ok((jar, view))
}

async fn find_member(
    connection: &mut SqliteConnection,
    member_id: &str,
) -> Result<Member, ApiError> {
    sqlx::query_as::<_, Member>(
        "SELECT id, full_name, pin_hash, failed_attempts, next_allowed_attempt
         FROM members WHERE id = ? AND roster_active = 1",
    )
    .bind(member_id)
    .fetch_optional(connection)
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Select an available team folder."))
}

async fn current_session(
    connection: &mut SqliteConnection,
    state: &AccessState,
    jar: &CookieJar,
) -> Result<Option<(MemberFolder, bool)>, ApiError> {
    let Some(cookie) = jar.get(COOKIE_NAME) else {
        return Ok(None);
    };
    let session = sqlx::query_as::<_, (String, String, bool)>(
        "SELECT m.id, m.full_name, s.setup_pending
         FROM folder_sessions s JOIN members m ON m.id = s.member_id
         WHERE s.token_hash = ? AND s.locked_at IS NULL AND s.expires_at > ?
           AND m.roster_active = 1
           AND s.setup_pending = (m.pin_hash IS NULL)",
    )
    .bind(session_hash(state, cookie.value()).as_slice())
    .bind(now())
    .fetch_optional(connection)
    .await?;
    Ok(session.map(|(member_id, display_name, setup_pending)| {
        (
            MemberFolder {
                member_id,
                display_name,
            },
            setup_pending,
        )
    }))
}

async fn start_session(
    connection: &mut SqliteConnection,
    state: &AccessState,
    jar: CookieJar,
    member_id: &str,
    setup_pending: bool,
) -> Result<CookieJar, ApiError> {
    let timestamp = now();
    revoke_session(connection, state, &jar, timestamp).await?;
    sqlx::query("DELETE FROM folder_sessions WHERE expires_at <= ?")
        .bind(timestamp)
        .execute(&mut *connection)
        .await?;
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(ApiError::internal)?;
    let token = hex::encode(random);
    sqlx::query(
        "INSERT INTO folder_sessions (token_hash, member_id, expires_at, setup_pending)
         VALUES (?, ?, ?, ?)",
    )
    .bind(session_hash(state, &token).as_slice())
    .bind(member_id)
    .bind(
        timestamp
            + if setup_pending {
                SETUP_SECONDS
            } else {
                SESSION_SECONDS
            },
    )
    .bind(setup_pending)
    .execute(connection)
    .await?;
    Ok(jar.add(session_cookie(state, token)))
}

async fn revoke_session(
    connection: &mut SqliteConnection,
    state: &AccessState,
    jar: &CookieJar,
    timestamp: i64,
) -> Result<(), ApiError> {
    if let Some(cookie) = jar.get(COOKIE_NAME) {
        sqlx::query(
            "UPDATE folder_sessions SET locked_at = ? WHERE token_hash = ? AND locked_at IS NULL",
        )
        .bind(timestamp)
        .bind(session_hash(state, cookie.value()).as_slice())
        .execute(connection)
        .await?;
    }
    Ok(())
}

fn session_hash(state: &AccessState, token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(state.team_key);
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

fn session_cookie(state: &AccessState, value: String) -> Cookie<'static> {
    Cookie::build((COOKIE_NAME, value))
        .path(API_PATH)
        .http_only(true)
        .same_site(SameSite::Strict)
        .secure(state.secure_cookie)
        .build()
}

fn validate_pin(pin: &str, length: usize) -> Result<(), ApiError> {
    if pin.len() == length && pin.bytes().all(|digit| digit.is_ascii_digit()) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("Enter a {length}-digit PIN using numbers only."),
        ))
    }
}

fn argon2(secret: &[u8; 32]) -> Result<Argon2<'_>, ApiError> {
    Argon2::new_with_secret(
        secret,
        Algorithm::Argon2id,
        Version::V0x13,
        Params::default(),
    )
    .map_err(ApiError::internal)
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
    retry_after: Option<u64>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }

    fn already_set() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "This folder already has a six-digit PIN. Select it again to unlock it.",
        )
    }

    fn paused(seconds: i64) -> Self {
        let mut error = Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many incorrect PINs. Try again in {seconds} seconds."),
        );
        error.retry_after = Some(seconds as u64);
        error
    }

    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        log::error!("Folder access failed: {error}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Folder access is temporarily unavailable.",
        )
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::internal(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(FolderError {
                message: self.message,
            }),
        )
            .into_response();
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use serde_json::Value;
    use sqlx::sqlite::SqlitePoolOptions;
    use tower::ServiceExt;

    use super::*;

    const TEAM_KEY: [u8; 32] = [17; 32];
    const CARL: &str = "carl-nathaniel-onang";
    const ARIAN: &str = "arian-rashmil-santiago";

    struct Reply {
        status: StatusCode,
        body: Value,
        headers: HeaderMap,
    }

    impl Reply {
        fn cookie(&self) -> &str {
            self.headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
        }
    }

    async fn call(app: &Router, cookie: Option<&str>, action: FolderAction) -> Reply {
        let mut request = Request::post(API_PATH)
            .header(TEAM_HEADER, hex::encode(TEAM_KEY))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let request = request
            .body(Body::from(serde_json::to_vec(&action).unwrap()))
            .unwrap();
        let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: serde_json::from_slice(&to_bytes(body, 4096).await.unwrap()).unwrap(),
        }
    }

    fn set_pin(pin: &str, confirmation: &str) -> FolderAction {
        FolderAction::Setup {
            pin: pin.into(),
            confirmation: confirmation.into(),
        }
    }

    fn enter_pin(member_id: &str, pin: &str) -> FolderAction {
        FolderAction::Unlock {
            member_id: member_id.into(),
            pin: pin.into(),
        }
    }

    #[tokio::test]
    async fn roster_folders_require_separate_pin_setup_and_sessions() {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        MIGRATIONS.run(&db).await.unwrap();
        let app = router(AccessState {
            db: db.clone(),
            pin_secret: [93; 32],
            team_key: TEAM_KEY,
            secure_cookie: false,
        });
        let no_link = Request::post(API_PATH)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&FolderAction::Current).unwrap(),
            ))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(no_link).await.unwrap().status(),
            StatusCode::FORBIDDEN,
        );
        let dashboard = call(&app, None, FolderAction::Current).await;
        assert_eq!(dashboard.body["view"], "dashboard");
        let folders = dashboard.body["folders"].as_array().unwrap();
        assert_eq!(folders.len(), 10);
        assert_eq!(folders[0]["display_name"], "Carl Nathaniel Onang");
        assert_eq!(folders[7]["display_name"], "Kyle David Crisostomo");
        let select = |member_id: &str| FolderAction::Select {
            member_id: member_id.into(),
        };
        let first = call(&app, None, select(CARL)).await;
        assert_eq!(first.body["view"], "enter_pin");
        assert_eq!(first.body["starter"], true);
        assert_eq!(
            call(&app, None, select("pilot-avery-tan")).await.status,
            StatusCode::NOT_FOUND,
        );
        assert_eq!(
            call(&app, None, set_pin("001234", "001234")).await.status,
            StatusCode::CONFLICT,
        );
        assert_eq!(
            call(&app, None, enter_pin(CARL, "9999")).await.status,
            StatusCode::UNAUTHORIZED,
        );

        let canceled = call(&app, None, enter_pin(CARL, "1234")).await;
        assert_eq!(canceled.body["view"], "set_pin");
        call(&app, Some(canceled.cookie()), FolderAction::Lock).await;
        assert_eq!(
            call(&app, Some(canceled.cookie()), set_pin("001234", "001234"))
                .await
                .status,
            StatusCode::CONFLICT,
        );

        let starter = call(&app, None, enter_pin(CARL, "1234")).await;
        let starter_cookie = Some(starter.cookie());
        assert_eq!(
            call(&app, starter_cookie, FolderAction::Current).await.body["view"],
            "set_pin",
        );
        for (pin, confirmation) in [("1234", "1234"), ("00A234", "00A234"), ("001234", "001235")] {
            assert_eq!(
                call(&app, starter_cookie, set_pin(pin, confirmation))
                    .await
                    .status,
                StatusCode::BAD_REQUEST,
            );
        }
        let carl = call(&app, starter_cookie, set_pin("001234", "001234")).await;
        assert_eq!(carl.body["view"], "open");
        assert_eq!(carl.body["folder"]["member_id"], CARL);
        assert!(carl.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("HttpOnly"));
        let stored: String = sqlx::query_scalar("SELECT pin_hash FROM members WHERE id = ?")
            .bind(CARL)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(stored.starts_with("$argon2id$"));
        assert_eq!(
            call(&app, starter_cookie, set_pin("999999", "999999"))
                .await
                .status,
            StatusCode::CONFLICT,
        );
        assert_eq!(
            call(&app, None, enter_pin(CARL, "1234")).await.status,
            StatusCode::CONFLICT,
        );

        let arian_setup = call(&app, None, enter_pin(ARIAN, "1234")).await;
        let arian = call(
            &app,
            Some(arian_setup.cookie()),
            set_pin("004321", "004321"),
        )
        .await;
        assert_eq!(arian.body["folder"]["member_id"], ARIAN);
        let carl_cookie = Some(carl.cookie());
        call(&app, carl_cookie, FolderAction::Lock).await;
        assert_eq!(
            call(&app, carl_cookie, FolderAction::Current).await.body["view"],
            "dashboard",
        );
        assert_eq!(call(&app, None, select(CARL)).await.body["starter"], false);
        let reopened = call(&app, None, enter_pin(CARL, "001234")).await;
        assert_eq!(
            reopened.body["folder"]["display_name"],
            "Carl Nathaniel Onang"
        );
        assert_ne!(reopened.cookie(), carl.cookie());
        call(&app, Some(reopened.cookie()), FolderAction::Lock).await;

        let (one, two, three) = tokio::join!(
            call(&app, None, enter_pin(CARL, "000000")),
            call(&app, None, enter_pin(CARL, "000000")),
            call(&app, None, enter_pin(CARL, "000000")),
        );
        let mut outcomes = [
            one.status.as_u16(),
            two.status.as_u16(),
            three.status.as_u16(),
        ];
        outcomes.sort_unstable();
        assert_eq!(outcomes, [401, 401, 429]);
        assert_eq!(
            call(&app, None, enter_pin(CARL, "001234")).await.status,
            StatusCode::TOO_MANY_REQUESTS,
        );
        assert_eq!(
            call(&app, Some(arian.cookie()), FolderAction::Current)
                .await
                .body["folder"]["display_name"],
            "Arian Rashmil Santiago",
        );
        assert_eq!(
            call(&app, None, enter_pin(ARIAN, "004321")).await.body["view"],
            "open",
        );
    }
}
