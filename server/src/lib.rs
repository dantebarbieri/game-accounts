pub mod admin;
pub mod auth;
pub mod config;
pub mod error;
pub mod events;
pub mod history;
pub mod http;
pub mod keys;
pub mod legacy;
pub mod manual;
pub mod matches;
pub mod matchmaking;
pub mod oauth;
pub mod passkeys;
pub mod push;
pub mod push_delivery;
pub mod queue;
pub mod rating_store;
pub mod recovery;
mod scorecard_preview;
pub mod social;

use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Newer migrations are additive, so a rolled-back release must accept them.
pub async fn migrate(db: &PgPool) -> anyhow::Result<()> {
    sqlx::migrate!("./migrations")
        .set_ignore_missing(true)
        .run(db)
        .await?;
    Ok(())
}

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub auth: auth::AuthState,
    pub config: Arc<config::Config>,
    pub queue: Arc<Mutex<queue::Matchmaker>>,
    pub shutdown: tokio::sync::watch::Receiver<bool>,
}
