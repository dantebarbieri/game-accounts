use sqlx::{PgPool, Row};
use uuid::Uuid;

async fn account(db: &PgPool, kind: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO accounts(id,kind,name) VALUES($1,$2,$3)")
        .bind(id)
        .bind(kind)
        .bind(format!("a{}", id.simple()))
        .execute(db)
        .await
        .unwrap();
    id
}

#[sqlx::test(migrations = "./migrations")]
async fn bot_accounts_cannot_authenticate_or_use_social_features(db: PgPool) {
    let bot = account(&db, "bot").await;
    let human = account(&db, "full").await;
    for (query, second) in [
        (
            "INSERT INTO oauth_identities(provider,subject,account_id) VALUES('github','123',$1)",
            None,
        ),
        (
            "INSERT INTO sessions(id,account_id,family_id,expires_at) VALUES(gen_random_uuid(),$1,gen_random_uuid(),now()+interval '1 day')",
            None,
        ),
        (
            "INSERT INTO friendships(a,b,status,requested_by) VALUES(least($1,$2),greatest($1,$2),'pending',$2)",
            Some(human),
        ),
        (
            "INSERT INTO blocks(blocker,blocked) VALUES($1,$2)",
            Some(human),
        ),
        (
            "INSERT INTO reports(id,reporter,target,reason,context) VALUES(gen_random_uuid(),$2,$1,'spam','{}')",
            Some(human),
        ),
    ] {
        let query = sqlx::query(query).bind(bot);
        let result = if let Some(other) = second {
            query.bind(other).execute(&db).await
        } else {
            query.execute(&db).await
        };
        assert_eq!(
            result
                .unwrap_err()
                .as_database_error()
                .unwrap()
                .code()
                .as_deref(),
            Some("23514")
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn only_humans_are_unique_per_match_not_bot_strategies(db: PgPool) {
    let bot = account(&db, "bot").await;
    let human = account(&db, "full").await;
    sqlx::query("INSERT INTO games(id,display_name,origin,credential_hash) VALUES('skyjo','Skyjo','https://skyjo.example.test','\\x01')").execute(&db).await.unwrap();
    let match_id = Uuid::new_v4();
    sqlx::query("INSERT INTO matches(id,game_id,local_ref,pool,rules_version,source,time_control,open_payload,open_eligibility,room_code) VALUES($1,'skyjo',$1,'skyjo:ffa','1','room','{}','{}','{}','TEST')").bind(match_id).execute(&db).await.unwrap();
    for (seat, id, is_bot) in [(0, human, false), (1, bot, true), (2, bot, true)] {
        sqlx::query("INSERT INTO match_players(match_id,seat,account_id,bot_at_open,rated) VALUES($1,$2,$3,$4,false)").bind(match_id).bind(seat).bind(id).bind(is_bot).execute(&db).await.unwrap();
    }
    let error=sqlx::query("INSERT INTO match_players(match_id,seat,account_id,bot_at_open,rated) VALUES($1,3,$2,false,false)").bind(match_id).bind(human).execute(&db).await.unwrap_err();
    assert!(error.as_database_error().unwrap().is_unique_violation());
    let count: i64 = sqlx::query("SELECT count(*) AS n FROM match_players WHERE match_id=$1")
        .bind(match_id)
        .fetch_one(&db)
        .await
        .unwrap()
        .get("n");
    assert_eq!(count, 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_single_origin_migration_survives_a_rollback(db: PgPool) {
    let id = account(&db, "full").await;
    // The previous release does not know about the new column.
    sqlx::query("INSERT INTO passkeys(cred_id,account_id,passkey,label) VALUES('a',$1,'{}','Old')")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    // The rollback step in docs/single-origin.md, then deploying again.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=6")
        .execute(&db)
        .await
        .unwrap();
    accounts_server::migrate(&db).await.unwrap();
    let host: String = sqlx::query_scalar("SELECT rp_id FROM passkeys")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(host, "accounts.danteb.com");
    // From this release on, a newer migration no longer stops an older server.
    sqlx::query("INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES(9999,'later',true,'\\x00',0)")
        .execute(&db)
        .await
        .unwrap();
    accounts_server::migrate(&db).await.unwrap();
}
