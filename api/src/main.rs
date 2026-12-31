mod download;
mod embeddings;
mod error;
mod images;
mod input;
mod models;
mod processing;
mod profiles;
mod stats;
mod tags;
mod text;

use std::{path::PathBuf, sync::Arc};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, patch, post},
};
use object_store::{ObjectStore, aws::AmazonS3Builder};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tanlogs_client::TanLogsLayer;
use tokio::sync::Notify;
use tower_http::{
    cors::CorsLayer,
    trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer},
};
use tracing::Level;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Clone)]
pub struct AppState {
    pool: PgPool,
    store: Arc<dyn ObjectStore>,
    media_base_url: String,
    embed_wake: Arc<Notify>,
    text: Arc<text::TextEncoder>,
}

async fn health() -> &'static str {
    "ok"
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();

    let tanlogs = std::env::var("TANLOGS_ADDR").ok().and_then(|addr| {
        match TanLogsLayer::new(&addr, "imgtagr") {
            Ok(layer) => Some(layer),
            Err(err) => {
                eprintln!("tanlogs: couldn't connect to {addr}: {err:#}");
                None
            }
        }
    });

    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "api=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .with(tanlogs)
        .init();

    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://imgtagr:imgtagr@localhost:5432/imgtagr".into());

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await?;

    sqlx::migrate!().run(&pool).await?;

    let store: Arc<dyn ObjectStore> = Arc::new(AmazonS3Builder::from_env().build()?);

    let media_base_url = std::env::var("MEDIA_BASE_URL").unwrap_or_else(|_| "/media".into());

    let model_dir: PathBuf = std::env::var("MODEL_DIR")
        .unwrap_or_else(|_| "models".into())
        .into();

    let state = AppState {
        pool,
        store,
        media_base_url: media_base_url.trim_end_matches('/').to_string(),
        embed_wake: Arc::new(Notify::new()),
        text: text::TextEncoder::start(model_dir.clone()),
    };

    embeddings::spawn_worker(state.clone(), model_dir);

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/profiles", get(profiles::list).post(profiles::create))
        .route("/api/profiles/{id}/login", post(profiles::login))
        .route(
            "/api/session",
            get(profiles::current).delete(profiles::logout),
        )
        .route(
            "/api/images",
            get(images::list)
                .post(images::upload)
                .layer(DefaultBodyLimit::max(images::MAX_UPLOAD_BYTES)),
        )
        .route("/api/images/{id}", patch(images::update))
        .route("/api/images/{id}/similar", get(images::similar))
        .route("/api/images/stats", get(images::stats))
        .route("/api/images/delete", post(images::delete))
        .route("/api/images/download", post(download::download))
        .route("/api/images/tags", post(tags::add_to_images))
        .route("/api/images/{id}/tags", post(tags::add_to_image))
        .route(
            "/api/images/{id}/tags/{tag_id}",
            delete(tags::remove_from_image),
        )
        .route("/api/stats", get(stats::instance))
        .route("/api/tags", get(tags::list))
        .route("/api/tags/{id}", patch(tags::update).delete(tags::delete))
        .route("/api/tags/{id}/merge", post(tags::merge))
        .route("/api/tags/{id}/download", post(download::download_tag))
        .layer(CorsLayer::permissive())
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .with_state(state);

    let port = std::env::var("API_PORT").unwrap_or_else(|_| "3000".into());
    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {addr}");
    axum::serve(listener, app).await?;

    Ok(())
}
