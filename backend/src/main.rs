mod access;
mod documents;
mod r2;
mod zip_dates;

use std::{env, io, path::Path, time::Duration};

use app::{shell, App};
use axum::Router;
use leptos::prelude::*;
use leptos_axum::{generate_route_list, LeptosRoutes};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    simple_logger::init_with_level(log::Level::Info)?;

    let conf = get_configuration(None)?;
    let addr = conf.leptos_options.site_addr;
    let leptos_options = conf.leptos_options;
    let pin_secret = secret("BPM_PIN_SECRET")?;
    let team_key = secret("BPM_TEAM_KEY")?;
    if pin_secret == team_key {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "BPM_PIN_SECRET and BPM_TEAM_KEY must be independent values",
        )
        .into());
    }
    let database_path = env::var("BPM_DB_PATH").unwrap_or_else(|_| "data/bpm.sqlite3".into());
    if let Some(parent) = Path::new(&database_path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent).await?;
    }
    let db = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&database_path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await?;
    access::MIGRATIONS.run(&db).await?;
    let access_state = access::AccessState {
        db,
        pin_secret,
        team_key,
        secure_cookie: !addr.ip().is_loopback(),
    };
    let storage_root = Path::new(&database_path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("objects");
    tokio::fs::create_dir_all(&storage_root).await?;
    let document_state =
        documents::DocumentState::new(access_state.clone(), storage_root, r2::R2::from_env()?);

    let routes = generate_route_list(App);
    let app: Router = Router::new()
        .leptos_routes(&leptos_options, routes, {
            let leptos_options = leptos_options.clone();
            move || shell(leptos_options.clone())
        })
        .fallback(leptos_axum::file_and_error_handler(shell))
        .with_state(leptos_options)
        .merge(access::router(access_state))
        .merge(documents::router(document_state));

    let listener = tokio::net::TcpListener::bind(addr).await?;
    log::info!("BPM Appellete is listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}

fn secret(name: &str) -> Result<[u8; 32], io::Error> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must contain 64 hexadecimal characters"),
        )
    };
    let value = env::var(name).map_err(|_| invalid())?;
    let mut key = [0; 32];
    hex::decode_to_slice(value, &mut key).map_err(|_| invalid())?;
    Ok(key)
}
