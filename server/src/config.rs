use serde::Deserialize;
use std::{env, net::SocketAddr, path::Path};

#[derive(Clone, Debug, Deserialize)]
pub struct GameConfig {
    pub id: String,
    pub display_name: String,
    pub origin: String,
    pub credential_file: String,
}

#[derive(Clone)]
pub struct Config {
    pub public_origin: String,
    pub public_bind: SocketAddr,
    pub internal_bind: SocketAddr,
    pub database_url: String,
    pub games: Vec<GameConfig>,
    pub vapid_key: Option<String>,
    pub vapid_subject: String,
    pub vapid_public_key: Option<String>,
}

pub fn secret(name: &str) -> anyhow::Result<Option<String>> {
    if let Ok(path) = env::var(format!("{name}_FILE")) {
        return Ok(Some(
            std::fs::read_to_string(Path::new(&path))?.trim().to_owned(),
        ));
    }
    Ok(env::var(name).ok().filter(|v| !v.is_empty()))
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let public_origin = env::var("ACCOUNTS_PUBLIC_URL")
            .unwrap_or_else(|_| "https://accounts.danteb.com".into());
        let parsed = url::Url::parse(&public_origin)?;
        anyhow::ensure!(
            parsed.scheme() == "https" && parsed.origin().ascii_serialization() == public_origin,
            "ACCOUNTS_PUBLIC_URL must be an HTTPS origin"
        );
        let games: Vec<GameConfig> =
            serde_json::from_str(&std::fs::read_to_string(env::var("ACCOUNTS_GAMES_FILE")?)?)?;
        anyhow::ensure!(!games.is_empty(), "at least one game must be configured");
        let mut origins = std::collections::BTreeSet::new();
        let mut ids = std::collections::BTreeSet::new();
        for game in &games {
            let origin = url::Url::parse(&game.origin)?;
            anyhow::ensure!(
                origin.scheme() == "https" && origin.origin().ascii_serialization() == game.origin,
                "game origin must be an HTTPS origin"
            );
            anyhow::ensure!(
                ids.insert(&game.id) && origins.insert(&game.origin),
                "duplicate game id or origin"
            );
        }
        Ok(Self {
            public_origin,
            public_bind: env::var("ACCOUNTS_PUBLIC_BIND")
                .unwrap_or_else(|_| "0.0.0.0:8080".into())
                .parse()?,
            internal_bind: env::var("ACCOUNTS_INTERNAL_BIND")?.parse()?,
            database_url: env::var("DATABASE_URL")?,
            games,
            vapid_key: secret("ACCOUNTS_VAPID_PRIVATE_KEY")?,
            vapid_subject: env::var("ACCOUNTS_VAPID_SUBJECT")
                .unwrap_or_else(|_| "https://accounts.danteb.com".into()),
            vapid_public_key: env::var("ACCOUNTS_VAPID_PUBLIC_KEY").ok(),
        })
    }
}
