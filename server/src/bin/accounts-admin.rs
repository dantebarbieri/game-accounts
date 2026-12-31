use accounts_server::{admin, config::Config, rating_store};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    GrantOwner {
        account: Uuid,
    },
    /// Print a single-use link that lets a saved account add a new passkey.
    RecoveryLink {
        account: Uuid,
    },
    Recompute {
        pool: String,
    },
    Void {
        match_id: Uuid,
        reason: String,
    },
    VoidBotMatches,
    Bots {
        #[command(subcommand)]
        command: BotsCommand,
    },
    Calibration {
        #[command(subcommand)]
        command: CalibrationCommand,
    },
    Legacy {
        #[command(subcommand)]
        command: LegacyCommand,
    },
    SyncGames,
    Games {
        #[command(subcommand)]
        command: GamesCommand,
    },
    RotateKeys {
        target_kid: String,
        #[arg(long)]
        compromised: Option<String>,
    },
}
#[derive(Subcommand)]
enum BotsCommand {
    Sync {
        #[arg(long)]
        manifest: std::path::PathBuf,
    },
}
#[derive(Subcommand)]
enum GamesCommand {
    AcceptingNew {
        game: String,
        #[arg(value_enum)]
        state: Switch,
    },
}
#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}
#[derive(Subcommand)]
enum CalibrationCommand {
    Import { file: std::path::PathBuf },
}
#[derive(Subcommand)]
enum LegacyCommand {
    ImportSkyjo {
        #[arg(
            long,
            required_unless_present = "database_url_env",
            conflicts_with = "database_url_env"
        )]
        file: Option<std::path::PathBuf>,
        #[arg(long, required_unless_present = "file")]
        database_url_env: Option<String>,
        #[arg(long, required = true)]
        restore_verified: bool,
    },
    PurgeSkyjo,
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;
    accounts_server::migrate(&db).await?;
    match cli.command {
        Command::VoidBotMatches => {
            let voided = rating_store::void_bot_matches(&db)
                .await
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
            println!("{}", json!({"bot_matches_voided":voided}));
        }
        Command::Games {
            command: GamesCommand::AcceptingNew { game, state },
        } => {
            let accepting_new = matches!(state, Switch::On);
            admin::set_accepting_new(&db, &game, accepting_new)
                .await
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
            println!("{}", json!({"game":game,"accepting_new":accepting_new}));
        }
        Command::Legacy { command } => match command {
            LegacyCommand::ImportSkyjo {
                file,
                database_url_env,
                restore_verified,
            } => {
                anyhow::ensure!(
                    restore_verified,
                    "verify a scratch restore before importing"
                );
                let users = if let Some(file) = file {
                    serde_json::from_slice::<Vec<accounts_server::legacy::LegacyUser>>(
                        &std::fs::read(file)?,
                    )?
                } else {
                    let variable =
                        database_url_env.ok_or_else(|| anyhow::anyhow!("source is required"))?;
                    let source = sqlx::postgres::PgPoolOptions::new()
                        .max_connections(1)
                        .connect(&std::env::var(variable)?)
                        .await?;
                    let mut tx = source.begin().await?;
                    sqlx::query("SET TRANSACTION READ ONLY")
                        .execute(&mut *tx)
                        .await?;
                    let users = sqlx::query_as::<_, accounts_server::legacy::LegacyUser>(
                        "SELECT id,username,password_hash FROM public.users ORDER BY id",
                    )
                    .fetch_all(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    source.close().await;
                    users
                };
                let summary = accounts_server::legacy::import_skyjo(&db, users).await?;
                println!("{}", serde_json::to_string(&summary)?);
            }
            LegacyCommand::PurgeSkyjo => {
                let purged = accounts_server::legacy::purge(&db)
                    .await
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                println!("{}", json!({"purged":purged}));
            }
        },
        Command::RotateKeys {
            target_kid,
            compromised,
        } => {
            accounts_server::keys::rotate_keys(&db, &target_kid, compromised.as_deref())
                .await
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        }
        Command::GrantOwner { account } => {
            let mut tx = db.begin().await?;
            let changed = sqlx::query(
                "UPDATE accounts SET is_owner=true WHERE id=$1 AND kind='full' AND status='active'",
            )
            .bind(account)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            anyhow::ensure!(changed == 1, "full active account not found");
            admin::audit(
                &mut tx,
                None,
                "grant_owner",
                &account.to_string(),
                json!({}),
            )
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            tx.commit().await?;
        }
        Command::RecoveryLink { account } => {
            let origin = accounts_server::config::public_origin()?;
            let token = accounts_server::recovery::create(&db, account).await?;
            println!("{origin}/accounts/recover#{token}");
        }
        Command::Recompute { pool } => rating_store::recompute(&db, Some(pool), None, None)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?,
        Command::Void { match_id, reason } => {
            rating_store::recompute(&db, None, Some((match_id, reason)), None)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?
        }
        Command::Bots {
            command: BotsCommand::Sync { manifest },
        } => admin::sync_bots(&db, serde_json::from_slice(&std::fs::read(manifest)?)?).await?,
        Command::Calibration {
            command: CalibrationCommand::Import { file },
        } => {
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(file)?)?;
            rating_store::import_calibration(&db, value)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        Command::SyncGames => {
            let config = Config::from_env()?;
            for game in &config.games {
                let credential = std::fs::read_to_string(&game.credential_file)?;
                anyhow::ensure!(credential.trim().len() >= 32, "game credential too short");
                sqlx::query("INSERT INTO games(id,display_name,origin,credential_hash) VALUES($1,$2,$3,$4) ON CONFLICT(id) DO UPDATE SET display_name=excluded.display_name,origin=excluded.origin,credential_hash=excluded.credential_hash")
                    .bind(&game.id).bind(&game.display_name).bind(&game.url).bind(Sha256::digest(credential.trim().as_bytes()).to_vec()).execute(&db).await?;
            }
        }
    }
    Ok(())
}
