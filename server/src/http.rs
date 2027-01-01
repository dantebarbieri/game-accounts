use crate::{
    AppState,
    error::{ApiError, ApiResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect},
    routing::{delete, get, post, put},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};
use uuid::Uuid;

/// Everything the proxy sends here: the portal at the root, the rest under `/accounts`.
pub fn public_app(state: AppState) -> Router {
    let auth = crate::auth::router(state.auth.clone()).layer(
        tower_http::timeout::TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            std::time::Duration::from_secs(20),
        ),
    );
    Router::new()
        .route("/", get(page))
        .route("/sw.js", get(service_worker))
        .route("/manifest.webmanifest", get(manifest))
        .route("/accounts", get(account_home))
        .route("/accounts/", get(account_home))
        .nest(
            "/accounts",
            public_routes()
                .with_state(state)
                .merge(auth)
                .nest_service("/static", ServeDir::new("server/static")),
        )
        // Without this, browsers guess a lifetime and mix old CSS with new HTML.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
}
/// Served under `/accounts`.
pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/v1/config", get(client_config))
        .route("/v1/ready", get(ready))
        .route(
            "/v1/me",
            get(crate::social::me)
                .patch(crate::social::update_me)
                .delete(crate::admin::delete_account),
        )
        .route("/v1/profiles/{id}", get(crate::social::profile))
        .route("/v1/me/games", get(crate::social::my_games))
        .route("/v1/me/export", get(crate::social::export))
        .route("/v1/me/activity", get(crate::history::feed))
        .route("/v1/me/history", get(crate::history::list))
        .route(
            "/v1/me/reviews/{game}/{local}",
            put(crate::history::save_review),
        )
        .route("/v1/me/history/filters", get(crate::history::filters))
        .route(
            "/v1/me/history/{id}",
            get(crate::history::detail).delete(crate::manual::unlink),
        )
        .route(
            "/v1/me/manual-games",
            get(crate::manual::list).post(crate::manual::save),
        )
        .route(
            "/v1/me/manual-games/{client}",
            get(crate::manual::get_one).delete(crate::manual::remove),
        )
        .route(
            "/v1/me/manual-games/{client}/claim-links",
            post(crate::manual::create_links).delete(crate::manual::revoke_links),
        )
        .route(
            "/v1/me/manual-games/{client}/seats/{seat}",
            delete(crate::manual::release_seat),
        )
        .route(
            "/v1/me/history/{id}/share",
            get(crate::manual::share_state)
                .post(crate::manual::share)
                .delete(crate::manual::unshare),
        )
        .route("/v1/manual-shares/open", post(crate::manual::open_share))
        .route("/v1/manual-claims/check", post(crate::manual::check))
        .route("/v1/manual-claims/claim", post(crate::manual::claim))
        .route("/v1/me/signout-everywhere", post(crate::admin::signout_all))
        .route(
            "/v1/friends",
            get(crate::social::friends).post(crate::social::friend_request),
        )
        .route(
            "/v1/friends/{id}/accept",
            post(crate::social::accept_friend),
        )
        .route("/v1/friends/{id}", delete(crate::social::remove_friend))
        .route(
            "/v1/blocks/{id}",
            put(crate::social::block).delete(crate::social::unblock),
        )
        .route("/v1/reports", post(crate::social::report))
        .route("/v1/invites", post(crate::social::invite))
        .route("/v1/invites/{id}", delete(crate::social::dismiss_invite))
        .route("/v1/me/invites", get(crate::social::my_invites))
        .route("/v1/parties", post(crate::social::party))
        .route("/v1/events", get(crate::events::client))
        .route(
            "/v1/matchmaking/queue",
            post(crate::matchmaking::enqueue).delete(crate::matchmaking::leave),
        )
        .route(
            "/v1/matchmaking/casual",
            post(crate::matchmaking::enqueue_casual),
        )
        .route("/v1/matchmaking/state", get(crate::matchmaking::current))
        .route(
            "/v1/matchmaking/requests/{id}/accept",
            post(crate::matchmaking::accept),
        )
        .route("/v1/push/subscriptions", post(subscribe))
        .route("/v1/push/subscriptions/{id}", delete(unsubscribe))
        .route("/v1/leaderboards/{pool}", get(leaderboard))
        .route("/admin/accounts/{id}", post(crate::admin::moderate))
        .route("/admin/matches/{id}/void", post(crate::admin::void_match))
        .route("/admin/stale", post(crate::admin::stale))
        .route("/login", get(page))
        .route("/settings", get(page))
        .route("/history", get(page))
        .route("/profiles/{id}", get(page))
        .route("/claim/skyjo", get(page))
        .route("/recover", get(page))
        .route("/manual/claim", get(page))
        .route("/scorecard/{id}", get(crate::scorecard_preview::page))
        .route(
            "/scorecard/{id}/scores.png",
            get(crate::scorecard_preview::image),
        )
        .route("/admin", get(page))
}
pub fn internal_routes() -> Router<AppState> {
    Router::new()
        .route("/internal/v1/health", get(internal_health))
        .route("/internal/v1/accepting-new", post(accepting_new))
        .route("/internal/v1/matches/{local}", put(crate::matches::open))
        .route(
            "/internal/v1/matches/{local}/seat-outcomes",
            post(crate::matches::outcome),
        )
        .route(
            "/internal/v1/matches/{local}/result",
            post(crate::matches::result),
        )
        .route(
            "/internal/v1/matches/{local}/abandon",
            post(crate::matches::abandon),
        )
        .route("/internal/v1/matches/{local}/turn", post(turn))
        .route("/internal/v1/history/{local}", put(crate::history::report))
        .route(
            "/internal/v1/room-requests/{id}",
            post(crate::matchmaking::ack),
        )
        .route("/internal/v1/events", get(crate::events::internal))
        .route("/internal/v1/bots", get(bots))
        .route("/internal/v1/legacy/skyjo/map", get(crate::legacy::mapping))
        .route("/internal/v1/presence", post(presence))
        .route("/.well-known/jwks.json", get(jwks))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptingNew {
    accepting_new: bool,
}
async fn accepting_new(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AcceptingNew>,
) -> ApiResult<Json<Value>> {
    let game = crate::matches::game(&state, &headers).await?;
    crate::admin::set_accepting_new(&state.db, &game, body.accepting_new).await?;
    Ok(Json(json!({"accepting_new":body.accepting_new})))
}
async fn ready(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    sqlx::query("SELECT 1").execute(&state.db).await?;
    let keys = crate::auth::live_jwks(&state.auth).await?;
    if keys["keys"].as_array().is_none_or(|k| k.is_empty()) {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_signing_key".into(),
        ));
    }
    Ok(Json(json!({"ok":true})))
}
async fn client_config(State(state): State<AppState>) -> Json<Value> {
    let providers = ["discord", "github", "google"]
        .into_iter()
        .filter(|provider| state.auth.oauth.contains_key(*provider))
        .collect::<Vec<_>>();
    let game_options = state
        .config
        .games
        .iter()
        .map(|game| json!({"id":game.id,"name":game.display_name,"url":game.url,"matchmaking":crate::matchmaking::party_partition(&game.id).is_some()}))
        .collect::<Vec<_>>();
    Json(
        json!({"game_options":game_options,"providers":providers,"vapid_public_key":state.config.vapid_public_key}),
    )
}
async fn internal_health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    crate::matches::game(&state, &headers).await?;
    ready(State(state)).await
}
async fn jwks(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    crate::matches::game(&state, &headers).await?;
    Ok(Json(crate::auth::live_jwks(&state.auth).await?))
}
async fn page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
            (header::REFERRER_POLICY, "strict-origin-when-cross-origin"),
        ],
        Html(include_str!("../static/index.html")),
    )
}
async fn account_home() -> Redirect {
    Redirect::to("/accounts/settings")
}
async fn service_worker() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript")],
        include_str!("../static/sw.js"),
    )
}
async fn manifest() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        include_str!("../static/manifest.webmanifest"),
    )
}

#[derive(Deserialize)]
struct Subscription {
    endpoint: String,
    p256dh: String,
    auth: String,
    /// Left out, a choice stays as it was.
    games: Option<Vec<String>>,
    invites: Option<bool>,
}
async fn subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Subscription>,
) -> ApiResult<Json<Value>> {
    let id = crate::social::actor(&state, &headers).await?;
    crate::social::human(&state, id).await?;
    crate::push::validate(&body.endpoint).map_err(|_| ApiError::bad("invalid_push_endpoint"))?;
    if body.p256dh.len() > 128
        || body.auth.len() > 64
        || body
            .games
            .iter()
            .flatten()
            .any(|g| !state.config.games.iter().any(|c| &c.id == g))
    {
        return Err(ApiError::bad("invalid_subscription"));
    }
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT account_id FROM push_subscriptions WHERE endpoint=$1")
            .bind(&body.endpoint)
            .fetch_optional(&state.db)
            .await?;
    if existing.is_some_and(|owner| owner != id) {
        return Err(ApiError::conflict("subscription_owned"));
    }
    let subscription = Uuid::new_v4();
    let stored:Uuid=sqlx::query_scalar("INSERT INTO push_subscriptions(id,account_id,endpoint,p256dh,auth,games,invites) VALUES($1,$2,$3,$4,$5,COALESCE($6,'{}'),COALESCE($7,false)) ON CONFLICT(endpoint) DO UPDATE SET p256dh=excluded.p256dh,auth=excluded.auth,games=COALESCE($6,push_subscriptions.games),invites=COALESCE($7,push_subscriptions.invites),failures=0 WHERE push_subscriptions.account_id=excluded.account_id RETURNING id")
        .bind(subscription).bind(id).bind(body.endpoint).bind(body.p256dh).bind(body.auth).bind(body.games).bind(body.invites).fetch_one(&state.db).await?;
    Ok(Json(json!({"id":stored})))
}
async fn unsubscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let account = crate::social::actor(&state, &headers).await?;
    sqlx::query("DELETE FROM push_subscriptions WHERE id=$1 AND account_id=$2")
        .bind(id)
        .bind(account)
        .execute(&state.db)
        .await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
struct Turn {
    rev: i64,
    to_move: Vec<i32>,
    deadline: Option<DateTime<Utc>>,
}
async fn turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(local): Path<Uuid>,
    Json(body): Json<Turn>,
) -> ApiResult<Json<Value>> {
    let game = crate::matches::game(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM matches WHERE game_id=$1 AND local_ref=$2 AND status='open' FOR UPDATE",
    )
    .bind(&game)
    .bind(local)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let seats: Vec<i32> = sqlx::query_scalar("SELECT seat FROM match_players WHERE match_id=$1")
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    if body.rev < 0 || body.to_move.iter().any(|s| !seats.contains(s)) {
        return Err(ApiError::bad("invalid_turn"));
    }
    let changed=sqlx::query("INSERT INTO match_turns(match_id,rev,to_move,deadline) VALUES($1,$2,$3,$4) ON CONFLICT(match_id) DO UPDATE SET rev=excluded.rev,to_move=excluded.to_move,deadline=excluded.deadline,updated_at=now() WHERE match_turns.rev<excluded.rev")
        .bind(id).bind(body.rev).bind(&body.to_move).bind(body.deadline).execute(&mut *tx).await?.rows_affected()>0;
    if changed {
        let accounts:Vec<Uuid>=sqlx::query_scalar("SELECT account_id FROM match_players WHERE match_id=$1 AND seat=ANY($2) AND NOT bot_at_open").bind(id).bind(&body.to_move).fetch_all(&mut *tx).await?;
        for account in accounts {
            sqlx::query("INSERT INTO events(account_id,kind,payload) VALUES($1,'your_turn',$2)")
                .bind(account)
                .bind(json!({"game":game,"match":local,"deadline":body.deadline}))
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    // Delivery is a best-effort side effect after turn state is committed.
    if changed {
        crate::push_delivery::for_turn(&state, &game, id, local, body.rev).await;
    }
    Ok(Json(json!({"ok":true})))
}
async fn bots(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let game = crate::matches::game(&state, &headers).await?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('strategy',b.strategy,'strategy_version',b.strategy_version,'account_id',a.id,'name',a.name) FROM bot_profiles b JOIN accounts a ON a.id=b.account_id WHERE b.game_id=$1 AND a.status='active'").bind(game).fetch_all(&state.db).await?;
    Ok(Json(json!(rows)))
}
#[derive(Deserialize)]
struct Presence {
    account_id: Uuid,
    state: String,
    room_code: Option<String>,
}
async fn presence(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Presence>,
) -> ApiResult<Json<Value>> {
    let game = crate::matches::game(&state, &headers).await?;
    crate::social::human(&state, body.account_id).await?;
    if !["offline", "online", "in_lobby", "playing"].contains(&body.state.as_str()) {
        return Err(ApiError::bad("invalid_presence"));
    }
    sqlx::query("INSERT INTO presence(account_id,game_id,state,room_code,updated_at) VALUES($1,$2,$3,$4,now()) ON CONFLICT(account_id,game_id) DO UPDATE SET state=excluded.state,room_code=excluded.room_code,updated_at=now()")
        .bind(body.account_id).bind(game).bind(body.state).bind(body.room_code).execute(&state.db).await?;
    Ok(Json(json!({"ok":true})))
}
async fn leaderboard(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pool): Path<String>,
) -> ApiResult<Json<Value>> {
    crate::social::actor(&state, &headers).await?;
    let rows=sqlx::query("SELECT a.id,a.name::text,a.flag,a.kind,r.r,r.rd,r.games,r.algo,r.fixed FROM ratings r JOIN accounts a ON a.id=r.account_id WHERE r.pool=$1 AND a.status='active' AND a.kind<>'bot' AND NOT r.fixed AND r.games>=10 AND r.last_rated_at>now()-interval '30 days' ORDER BY CASE r.algo WHEN 'weng_lin' THEN r.r-3*r.rd ELSE r.r END DESC LIMIT 100").bind(pool).fetch_all(&state.db).await?;
    let mut rank = 0;
    Ok(Json(json!(rows.iter().map(|r|{
        let bot=r.get::<bool,_>("fixed");if !bot{rank+=1;}
        let mean=r.get::<f64,_>("r");let rating=if r.get::<String,_>("algo")=="weng_lin"{1500.+40.*(mean-25.)}else{mean};
        json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"flag":r.get::<Option<String>,_>("flag"),"bot":bot,"rank":if bot{None}else{Some(rank)},"rating":rating.round()})
    }).collect::<Vec<_>>())))
}
