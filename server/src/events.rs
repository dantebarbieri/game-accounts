use crate::{AppState, error::ApiResult};
use axum::{
    extract::State,
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use sqlx::Row;
use std::{convert::Infallible, time::Duration};

pub async fn client(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>> {
    let claims = crate::auth::verify_bearer(&state.auth, &headers).await?;
    let account = claims.sub;
    let expires = claims.exp;
    let mut shutdown = state.shutdown.clone();
    let cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let stream = stream::unfold(
        (state, account, expires, cursor),
        |(state, account, expires, mut cursor)| async move {
            if chrono::Utc::now().timestamp() >= expires {
                return None;
            }
            loop {
                let rows=sqlx::query("SELECT seq,kind,payload FROM events WHERE seq>$1 AND account_id=$2 ORDER BY seq LIMIT 100").bind(cursor).bind(account).fetch_all(&state.db).await;
                match rows {
                    Ok(rows) if !rows.is_empty() => {
                        let r = &rows[0];
                        cursor = r.get("seq");
                        let event = Event::default()
                            .id(cursor.to_string())
                            .event(r.get::<String, _>("kind"))
                            .data(r.get::<Value, _>("payload").to_string());
                        return Some((Ok(event), (state, account, expires, cursor)));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::error!(%error,"client event stream failed");
                        return None;
                    }
                }
                if chrono::Utc::now().timestamp() >= expires {
                    return None;
                }
                {
                    let mut queue = state.queue.lock().await;
                    if let Some(e) = queue.entries.get_mut(&account) {
                        e.connected = chrono::Utc::now();
                    }
                }
                if let Err(error)=sqlx::query("UPDATE accounts SET last_seen_at=now() WHERE id=$1 AND last_seen_at<now()-interval '10 seconds'").bind(account).execute(&state.db).await{
                    tracing::error!(%error,"presence heartbeat failed");
                    return None;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        },
    );
    let stream = stream.take_until(async move {
        let _ = shutdown.wait_for(|stopping| *stopping).await;
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default().interval(Duration::from_secs(10))))
}

pub async fn internal(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>> {
    let game = crate::matches::game(&state, &headers).await?;
    let mut shutdown = state.shutdown.clone();
    let cursor = headers
        .get("last-event-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<i64>().ok());
    // A snapshot on every reconnect is cheap and makes expired or unknown cursors safe.
    let rev_seq: i64 = sqlx::query_scalar("SELECT coalesce(max(seq),0)::bigint FROM revocations")
        .fetch_one(&state.db)
        .await?;
    let revocations=sqlx::query("SELECT seq,kind,subject,until FROM revocations WHERE until IS NULL OR until>now() ORDER BY seq").fetch_all(&state.db).await?;
    let revoked=revocations.iter().filter(|r|r.get::<String,_>("kind")=="sid").map(|r|json!({"sid":r.get::<String,_>("subject"),"until":r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("until")})).collect::<Vec<_>>();
    let suspended = revocations
        .iter()
        .filter(|r| r.get::<String, _>("kind") == "account")
        .map(|r| r.get::<String, _>("subject"))
        .collect::<Vec<_>>();
    let event_seq: i64 = sqlx::query_scalar("SELECT coalesce(max(seq),0)::bigint FROM events")
        .fetch_one(&state.db)
        .await?;
    let keys = crate::auth::live_jwks(&state.auth).await?;
    let snapshot = Event::default()
        .event("Snapshot")
        .id(event_seq.to_string())
        .data(
            json!({"revoked_sids":revoked,"suspended_accounts":suspended,"keys":keys}).to_string(),
        );
    let creating = {
        let queue = state.queue.lock().await;
        queue
            .requests
            .values()
            .filter(|r| {
                r.partition.game == game && matches!(r.state, crate::queue::RequestState::Creating)
            })
            .map(crate::matchmaking::create_event)
            .collect::<Vec<_>>()
    };
    let mut pending = std::collections::VecDeque::from([snapshot]);
    for event in creating {
        pending.push_back(Event::default().event("CreateRoom").data(event.to_string()));
    }
    let stream = stream::unfold(
        (
            state,
            game,
            cursor.unwrap_or(event_seq).min(event_seq),
            rev_seq,
            pending,
        ),
        |(state, game, mut seq, mut rev, mut pending)| async move {
            loop {
                if let Some(e) = pending.pop_front() {
                    return Some((Ok(e), (state, game, seq, rev, pending)));
                }
                let result:Result<_,sqlx::Error>=async{
                let events=sqlx::query("SELECT seq,kind,payload FROM events WHERE seq>$1 AND (game_id=$2 OR (game_id IS NULL AND account_id IS NULL)) ORDER BY seq LIMIT 100").bind(seq).bind(&game).fetch_all(&state.db).await?;
                let revs=sqlx::query("SELECT seq,kind,subject,until FROM revocations WHERE seq>$1 ORDER BY seq LIMIT 100").bind(rev).fetch_all(&state.db).await?;
                Ok((events,revs))
            }.await;
                match result {
                    Ok((events, revs)) => {
                        for r in revs {
                            rev = r.get("seq");
                            pending.push_back(Event::default().event("Revoked").data(json!({"kind":r.get::<String,_>("kind"),"subject":r.get::<String,_>("subject"),"until":r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("until")}).to_string()));
                        }
                        for r in events {
                            seq = r.get("seq");
                            pending.push_back(
                                Event::default()
                                    .id(seq.to_string())
                                    .event(r.get::<String, _>("kind"))
                                    .data(r.get::<Value, _>("payload").to_string()),
                            );
                        }
                    }
                    Err(error) => {
                        tracing::error!(%error,"internal event stream failed");
                        return None;
                    }
                }
                if pending.is_empty() {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        },
    );
    let stream = stream.take_until(async move {
        let _ = shutdown.wait_for(|stopping| *stopping).await;
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default().interval(Duration::from_secs(10))))
}
