use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString},
};
use sqlx::{ConnectOptions, PgPool};
use tokio::process::Command;
use uuid::Uuid;

#[sqlx::test(migrations = "./migrations")]
async fn admin_import_reads_skyjo_schema_and_retries_export_without_mutating_source(db: PgPool) {
    let legacy = Uuid::new_v4();
    let hash = Argon2::default()
        .hash_password(
            b"old password",
            &SaltString::encode_b64(b"skyjo-cli-test-salt").unwrap(),
        )
        .unwrap()
        .to_string();
    sqlx::query("CREATE TABLE public.users(id uuid PRIMARY KEY,username text NOT NULL,password_hash text NOT NULL)")
        .execute(&db).await.unwrap();
    sqlx::query("INSERT INTO public.users VALUES($1,'SkyjoAlice',$2)")
        .bind(legacy)
        .bind(&hash)
        .execute(&db)
        .await
        .unwrap();
    let url = db.connect_options().to_url_lossy().to_string();
    let output = Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
        .env("DATABASE_URL", &url)
        .env("SKYJO_TEST_DATABASE_URL", &url)
        .args([
            "legacy",
            "import-skyjo",
            "--database-url-env",
            "SKYJO_TEST_DATABASE_URL",
            "--restore-verified",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["imported"], 1);
    let path = std::env::temp_dir().join(format!("legacy-export-{legacy}.json"));
    std::fs::write(
        &path,
        serde_json::to_vec(
            &serde_json::json!([{"id":legacy,"username":"SkyjoAlice","password_hash":hash}]),
        )
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
        .env("DATABASE_URL", &url)
        .args(["legacy", "import-skyjo", "--restore-verified", "--file"])
        .arg(&path)
        .output()
        .await
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["existing"], 1);
    let source: String = sqlx::query_scalar("SELECT password_hash FROM public.users WHERE id=$1")
        .bind(legacy)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(source, hash);
    let no_restore = Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
        .env("DATABASE_URL", &url)
        .args([
            "legacy",
            "import-skyjo",
            "--database-url-env",
            "SKYJO_TEST_DATABASE_URL",
        ])
        .output()
        .await
        .unwrap();
    assert!(!no_restore.status.success());
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_games_accepting_new_persists_both_states_and_rejects_bad_targets(db: PgPool) {
    sqlx::query("INSERT INTO games(id,display_name,origin,credential_hash) VALUES('sorry','Sorry','https://sorry.example','\\x1234')")
        .execute(&db).await.unwrap();
    let url = db.connect_options().to_url_lossy().to_string();
    for (state, expected) in [("off", false), ("on", true)] {
        let output = Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
            .env("DATABASE_URL", &url)
            .args(["games", "accepting-new", "sorry", state])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["accepting_new"], expected);
        let actual: bool = sqlx::query_scalar("SELECT accepting_new FROM games WHERE id='sorry'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(actual, expected);
    }
    for (game, state) in [("unknown", "off"), ("sorry", "invalid")] {
        let output = Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
            .env("DATABASE_URL", &url)
            .args(["games", "accepting-new", game, state])
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_prints_a_recovery_link_only_for_a_saved_active_account(db: PgPool) {
    let url = db.connect_options().to_url_lossy().to_string();
    let link = async |id: Uuid| {
        Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
            .env("DATABASE_URL", &url)
            .env("ACCOUNTS_PUBLIC_URL", "https://games.example.test")
            .args(["recovery-link", &id.to_string()])
            .output()
            .await
            .unwrap()
    };
    let mut ids = Vec::new();
    for (kind, status) in [
        ("full", "active"),
        ("guest", "active"),
        ("full", "suspended"),
    ] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO accounts(id,kind,name,status) VALUES($1,$2,$1::text,$3)")
            .bind(id)
            .bind(kind)
            .bind(status)
            .execute(&db)
            .await
            .unwrap();
        ids.push(id);
    }
    let output = link(ids[0]).await;
    assert!(output.status.success());
    let printed = String::from_utf8(output.stdout).unwrap();
    let token = printed
        .trim_end()
        .strip_prefix("https://games.example.test/accounts/recover#")
        .unwrap();
    assert_eq!(token.len(), 43);
    assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
    let stored: (Vec<u8>, bool) = sqlx::query_as(
        "SELECT token_hash,expires_at BETWEEN now()+interval '167 hours' AND now()+interval '7 days' FROM recovery_links",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(stored, (accounts_server::auth::hash(token), true));
    let audit: String = sqlx::query_scalar("SELECT to_jsonb(audit_log)::text FROM audit_log")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(audit.contains("recovery_link_created") && !audit.contains(token));
    for id in [ids[1], ids[2], Uuid::new_v4()] {
        let output = link(id).await;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}
