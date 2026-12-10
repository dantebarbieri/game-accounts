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
