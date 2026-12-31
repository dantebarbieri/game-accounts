use crate::{
    AppState,
    error::{ApiError, ApiResult},
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn set_accepting_new(
    db: &sqlx::PgPool,
    game: &str,
    accepting_new: bool,
) -> ApiResult<()> {
    let mut tx = db.begin().await?;
    let changed = sqlx::query("UPDATE games SET accepting_new=$2 WHERE id=$1")
        .bind(game)
        .bind(accepting_new)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(ApiError::not_found());
    }
    audit(
        &mut tx,
        None,
        "game_accepting_new",
        game,
        json!({"accepting_new":accepting_new}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn owner(state: &AppState, headers: &HeaderMap) -> ApiResult<Uuid> {
    crate::auth::require_csrf(&state.auth, headers)?;
    let claims = crate::auth::verify_cookie(&state.auth, headers).await?;
    let id = claims.sub;
    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts a JOIN sessions s ON s.account_id=a.id WHERE a.id=$1 AND a.is_owner AND a.status='active' AND s.id=$2 AND s.revoked_at IS NULL AND s.expires_at>now() AND s.reauth_method='passkey' AND s.reauth_at>now()-interval '5 minutes')")
        .bind(id).bind(claims.sid).fetch_one(&state.db).await?;
    if allowed {
        Ok(id)
    } else {
        Err(ApiError::forbidden())
    }
}
pub async fn audit(
    conn: &mut PgConnection,
    actor: Option<Uuid>,
    action: &str,
    target: &str,
    data: Value,
) -> ApiResult<()> {
    sqlx::query("INSERT INTO audit_log(actor,action,target,data) VALUES($1,$2,$3,$4)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(data)
        .execute(conn)
        .await?;
    Ok(())
}
#[derive(Deserialize)]
pub struct Moderation {
    pub action: String,
    pub name: Option<String>,
    pub flag: Option<String>,
    pub reason: Option<String>,
}
pub async fn moderate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Moderation>,
) -> ApiResult<Json<Value>> {
    let actor = owner(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id=$1)")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        return Err(ApiError::not_found());
    }
    match body.action.as_str() {
        "rename" => {
            let name = body.name.ok_or_else(|| ApiError::bad("missing_name"))?;
            if !crate::social::valid_name(&name) {
                return Err(ApiError::bad("invalid_name"));
            }
            sqlx::query("UPDATE accounts SET name=$2,name_changed_at=now() WHERE id=$1")
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        "reset_avatar" => {
            sqlx::query("UPDATE accounts SET flag=NULL WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        "suspend" => {
            let reason = body
                .reason
                .as_ref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad("missing_reason"))?;
            sqlx::query("UPDATE accounts SET status='suspended' WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO sanctions(id,account_id,kind,reason,created_by) VALUES($1,$2,'suspend',$3,$4)").bind(Uuid::new_v4()).bind(id).bind(reason).bind(actor).execute(&mut *tx).await?;
            revoke_all(&mut tx, id).await?;
            sqlx::query("INSERT INTO revocations(kind,subject) VALUES('account',$1)")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        _ => return Err(ApiError::bad("unknown_admin_action")),
    }
    audit(
        &mut tx,
        Some(actor),
        &body.action,
        &id.to_string(),
        json!({"reason":body.reason}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn revoke_all(conn: &mut PgConnection, id: Uuid) -> ApiResult<()> {
    sqlx::query("INSERT INTO revocations(kind,subject,until) SELECT 'sid',id::text,now()+interval '15 minutes' FROM sessions WHERE account_id=$1 AND revoked_at IS NULL").bind(id).execute(&mut *conn).await?;
    sqlx::query("UPDATE sessions SET revoked_at=now() WHERE account_id=$1 AND revoked_at IS NULL")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}
pub async fn signout_all(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let id = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    revoke_all(&mut tx, id).await?;
    crate::history::activity(&mut tx, id, "signed_out_everywhere", None, None, json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn delete_account(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let claims = crate::auth::verify_bearer(&state.auth, &headers).await?;
    let id = claims.sub;
    let reauth:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=$1 AND account_id=$2 AND reauth_at>now()-interval '5 minutes' AND revoked_at IS NULL)")
        .bind(claims.sid).bind(id).fetch_one(&state.db).await?;
    if !reauth {
        return Err(ApiError::forbidden());
    }
    let mut tx = state.db.begin().await?;
    revoke_all(&mut tx, id).await?;
    crate::history::forget(&mut tx, id).await?;
    for query in [
        "DELETE FROM oauth_identities WHERE account_id=$1",
        "DELETE FROM passkeys WHERE account_id=$1",
        "DELETE FROM recovery_links WHERE account_id=$1",
        "DELETE FROM sessions WHERE account_id=$1",
        "DELETE FROM push_subscriptions WHERE account_id=$1",
        "DELETE FROM friendships WHERE a=$1 OR b=$1",
        "DELETE FROM blocks WHERE blocker=$1 OR blocked=$1",
    ] {
        sqlx::query(query).bind(id).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE accounts SET status='deleted',name=$2,flag=NULL,deleted_at=now(),is_owner=false WHERE id=$1").bind(id).bind(format!("deleted-{id}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO revocations(kind,subject) VALUES('account',$1)")
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        Some(id),
        "delete_account",
        &id.to_string(),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true,"backup_retention_days":28})))
}
pub async fn stale(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    // Read-only owner endpoints still require a same-origin JSON POST, avoiding cookie GET mutations.
    owner(&state, &headers).await?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(m) FROM matches m WHERE status='open' AND opened_at<now()-(CASE game_id WHEN 'stratego' THEN interval '3 hours' WHEN 'pandemic' THEN interval '12 hours' ELSE interval '6 hours' END)").fetch_all(&state.db).await?;
    Ok(Json(json!(rows)))
}
#[derive(Deserialize)]
pub struct Void {
    pub reason: String,
}
pub async fn void_match(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Void>,
) -> ApiResult<Json<Value>> {
    let actor = owner(&state, &headers).await?;
    crate::rating_store::recompute(&state.db, None, Some((id, body.reason)), Some(actor)).await?;
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
pub struct BotManifest {
    pub game: String,
    pub bots: Vec<Bot>,
}
#[derive(Deserialize)]
pub struct Bot {
    pub strategy: String,
    pub version: String,
    pub name: String,
    pub description: String,
}
pub async fn sync_bots(db: &sqlx::PgPool, manifest: BotManifest) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM games WHERE id=$1)")
        .bind(&manifest.game)
        .fetch_one(&mut *tx)
        .await?;
    anyhow::ensure!(exists, "unknown game");
    let mut seen = std::collections::BTreeSet::new();
    for bot in &manifest.bots {
        anyhow::ensure!(
            !bot.strategy.is_empty() && !bot.version.is_empty() && seen.insert(&bot.strategy),
            "invalid or duplicate strategy"
        );
        anyhow::ensure!(
            (3..=20).contains(&bot.name.len())
                && bot
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
            "invalid bot name"
        );
    }
    sqlx::query("UPDATE accounts SET status='retired' WHERE id IN (SELECT account_id FROM bot_profiles WHERE game_id=$1)").bind(&manifest.game).execute(&mut *tx).await?;
    for bot in manifest.bots {
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT account_id FROM bot_profiles WHERE game_id=$1 AND strategy=$2",
        )
        .bind(&manifest.game)
        .bind(&bot.strategy)
        .fetch_optional(&mut *tx)
        .await?;
        let id = existing.unwrap_or_else(Uuid::new_v4);
        sqlx::query("INSERT INTO accounts(id,kind,name,flag) VALUES($1,'bot',$2,'🤖') ON CONFLICT(id) DO UPDATE SET name=excluded.name,status='active',flag='🤖'")
            .bind(id).bind(bot.name).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO bot_profiles(account_id,game_id,strategy,strategy_version,description) VALUES($1,$2,$3,$4,$5) ON CONFLICT(account_id) DO UPDATE SET strategy_version=excluded.strategy_version,description=excluded.description")
            .bind(id).bind(&manifest.game).bind(bot.strategy).bind(bot.version).bind(bot.description).execute(&mut *tx).await?;
    }
    audit(&mut tx, None, "bots_sync", &manifest.game, json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    tx.commit().await?;
    Ok(())
}
pub async fn maintenance(state: &AppState) -> ApiResult<()> {
    crate::legacy::purge(&state.db).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM refresh_tokens WHERE rotated_at<now()-interval '1 day'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE expires_at<now()-interval '30 days' OR revoked_at<now()-interval '30 days'").execute(&mut *tx).await?;
    sqlx::query("DELETE FROM auth_flows WHERE expires_at<now()-interval '1 day'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM recovery_links WHERE expires_at<now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM revocations WHERE until<now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM events WHERE created_at<now()-interval '1 day'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM audit_log WHERE at<$1")
        .bind(Utc::now() - Duration::days(365))
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM reports WHERE created_at<now()-interval '1 year'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sanctions WHERE coalesce(lifted_at,until)<now()-interval '1 year'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM rate_limits WHERE window_at<now()-interval '30 days'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM invites WHERE expires_at<now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM held_names WHERE until_at<now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
