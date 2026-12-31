use crate::AppState;
use sqlx::Row;
use uuid::Uuid;

pub async fn for_turn(state: &AppState, game: &str, match_id: Uuid, local: Uuid, rev: i64) {
    if let Err(error) = deliver_turn(state, game, match_id, local, rev).await {
        tracing::error!(?error,%local,"turn notification delivery failed");
    }
}
async fn deliver_turn(
    state: &AppState,
    game: &str,
    match_id: Uuid,
    local: Uuid,
    rev: i64,
) -> crate::error::ApiResult<()> {
    let Some(key) = &state.config.vapid_key else {
        return Ok(());
    };
    let rows=sqlx::query("SELECT s.id,s.endpoint,s.p256dh,s.auth FROM push_subscriptions s JOIN match_players p ON p.account_id=s.account_id JOIN match_turns t ON t.match_id=p.match_id WHERE p.match_id=$1 AND p.seat=ANY(t.to_move) AND $2=ANY(s.games)")
        .bind(match_id).bind(game).fetch_all(&state.db).await?;
    let payload = turn_payload(&state.db, game, match_id, local).await?;
    for row in rows {
        let id: Uuid = row.get("id");
        let inserted=sqlx::query("INSERT INTO push_deliveries(subscription_id,match_id,turn_rev,kind) VALUES($1,$2,$3,'your_turn') ON CONFLICT DO NOTHING")
            .bind(id).bind(match_id).bind(rev).execute(&state.db).await?.rows_affected()>0;
        if !inserted {
            continue;
        }
        send(state, key, &row, &payload).await?;
    }
    Ok(())
}

pub async fn turn_payload(
    db: &sqlx::PgPool,
    game: &str,
    match_id: Uuid,
    local: Uuid,
) -> Result<crate::push::Payload, sqlx::Error> {
    Ok(crate::push::Payload {
        game: game.into(),
        match_id: local.to_string(),
        kind: crate::push::PushKind::YourTurn,
        room: sqlx::query_scalar("SELECT room_code FROM matches WHERE id=$1")
            .bind(match_id)
            .fetch_optional(db)
            .await?,
        from: None,
    })
}

/// Tell invited friends on the devices where they turned invite alerts on.
pub async fn for_invites(state: &AppState, game: &str, from: &str, invites: &[(Uuid, Uuid)]) {
    for (friend, invite) in invites {
        if let Err(error) = deliver_invite(state, game, from, *friend, *invite).await {
            tracing::error!(?error,%invite,"invite notification delivery failed");
        }
    }
}
async fn deliver_invite(
    state: &AppState,
    game: &str,
    from: &str,
    friend: Uuid,
    invite: Uuid,
) -> crate::error::ApiResult<()> {
    let Some(key) = &state.config.vapid_key else {
        return Ok(());
    };
    let rows = sqlx::query(
        "SELECT id,endpoint,p256dh,auth FROM push_subscriptions WHERE account_id=$1 AND invites",
    )
    .bind(friend)
    .fetch_all(&state.db)
    .await?;
    for row in rows {
        send(
            state,
            key,
            &row,
            &crate::push::Payload {
                game: game.into(),
                match_id: invite.to_string(),
                kind: crate::push::PushKind::Invite,
                room: None,
                from: Some(from.into()),
            },
        )
        .await?;
    }
    Ok(())
}

async fn send(
    state: &AppState,
    key: &str,
    row: &sqlx::postgres::PgRow,
    payload: &crate::push::Payload,
) -> crate::error::ApiResult<()> {
    let id: Uuid = row.get("id");
    let result = crate::push::send(
        &row.get::<String, _>("endpoint"),
        &row.get::<String, _>("p256dh"),
        &row.get::<String, _>("auth"),
        key,
        &state.config.vapid_subject,
        payload,
    )
    .await;
    if let Ok(status) = &result
        && [404, 410].contains(&status.as_u16())
    {
        // Push services can answer this for the first seconds of a subscription;
        // until it has settled, it only counts as a failure.
        let gone = sqlx::query(
            "DELETE FROM push_subscriptions WHERE id=$1 AND created_at<now()-interval '10 minutes'",
        )
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected();
        if gone > 0 {
            return Ok(());
        }
    }
    match result {
        Ok(status) if status.is_success() => {
            sqlx::query("UPDATE push_subscriptions SET failures=0,last_ok_at=now() WHERE id=$1")
                .bind(id)
                .execute(&state.db)
                .await?;
        }
        result => {
            tracing::warn!(?result,subscription=%id,"push service delivery failed");
            sqlx::query("UPDATE push_subscriptions SET failures=failures+1 WHERE id=$1")
                .bind(id)
                .execute(&state.db)
                .await?;
            sqlx::query("DELETE FROM push_subscriptions WHERE id=$1 AND failures>=5")
                .bind(id)
                .execute(&state.db)
                .await?;
        }
    }
    Ok(())
}
