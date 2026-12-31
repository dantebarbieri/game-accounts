use serde::Deserialize;
use std::{env, net::SocketAddr, path::Path};

#[derive(Clone, Debug, Deserialize)]
pub struct GameConfig {
    pub id: String,
    pub display_name: String,
    /// Where the game lives, such as `https://games.danteb.com/skyjo`.
    pub url: String,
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

pub fn public_origin() -> anyhow::Result<String> {
    let public_origin =
        env::var("ACCOUNTS_PUBLIC_URL").unwrap_or_else(|_| "https://games.danteb.com".into());
    let parsed = url::Url::parse(&public_origin)?;
    anyhow::ensure!(
        parsed.scheme() == "https" && parsed.origin().ascii_serialization() == public_origin,
        "ACCOUNTS_PUBLIC_URL must be an HTTPS origin"
    );
    Ok(public_origin)
}

/// A game's id is its path and its token audience, so it cannot be `accounts`.
pub fn validate_games(public_origin: &str, games: &[GameConfig]) -> anyhow::Result<()> {
    anyhow::ensure!(!games.is_empty(), "at least one game must be configured");
    let mut ids = std::collections::BTreeSet::new();
    for game in games {
        anyhow::ensure!(
            !game.id.is_empty()
                && game.id != "accounts"
                && game
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "invalid game id {:?}",
            game.id
        );
        anyhow::ensure!(
            game.url == format!("{public_origin}/{}", game.id),
            "url for {} must be {public_origin}/{}",
            game.id,
            game.id
        );
        anyhow::ensure!(ids.insert(&game.id), "duplicate game {}", game.id);
    }
    Ok(())
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let public_origin = public_origin()?;
        let games: Vec<GameConfig> =
            serde_json::from_str(&std::fs::read_to_string(env::var("ACCOUNTS_GAMES_FILE")?)?)?;
        validate_games(&public_origin, &games)?;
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
                .unwrap_or_else(|_| "https://games.danteb.com".into()),
            vapid_public_key: env::var("ACCOUNTS_VAPID_PUBLIC_KEY").ok(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_live_under_their_id_on_the_accounts_host() {
        let game = |id: &str, url: &str| GameConfig {
            id: id.into(),
            display_name: id.into(),
            url: url.into(),
            credential_file: "unused".into(),
        };
        let check = |games: &[GameConfig]| validate_games("https://games.example", games);
        let skyjo = game("skyjo", "https://games.example/skyjo");
        assert!(check(&[skyjo.clone(), game("flip7", "https://games.example/flip7")]).is_ok());
        assert!(check(&[]).is_err());
        assert!(check(&[skyjo.clone(), skyjo]).is_err());
        for url in [
            "http://games.example/skyjo",
            "https://skyjo.example/skyjo",
            "https://games.example",
            "https://games.example/",
            "https://games.example/skyjo/",
            "https://games.example/sorry",
            "https://games.example/skyjo?x",
            "https://user@games.example/skyjo",
            "https://games.example:8443/skyjo",
        ] {
            assert!(check(&[game("skyjo", url)]).is_err(), "{url}");
        }
        for id in ["accounts", "", "Skyjo", "a/b", ".."] {
            let url = format!("https://games.example/{id}");
            assert!(check(&[game(id, &url)]).is_err(), "{id}");
        }
    }
}
