use accounts_server::{AppState, auth, config::Config, http, queue::Matchmaker};
use axum::http::{HeaderValue, Method, header};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tower_http::{
    cors::CorsLayer, services::ServeDir, set_header::SetResponseHeaderLayer, trace::TraceLayer,
};

fn request_span(request: &axum::http::Request<axum::body::Body>) -> tracing::Span {
    tracing::info_span!("http_request",method=%request.method(),path=request.uri().path())
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "accounts_server=info,tower_http=info".into()),
        )
        .init();
    let config = Arc::new(Config::from_env()?);
    anyhow::ensure!(
        !config.internal_bind.ip().is_unspecified(),
        "internal listener must bind a specific private interface, not a wildcard"
    );
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(12)
        .connect(&config.database_url)
        .await?;
    sqlx::migrate!("./migrations").run(&db).await?;
    accounts_server::legacy::purge(&db)
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    for game in &config.games {
        let credential = std::fs::read_to_string(&game.credential_file)?;
        anyhow::ensure!(credential.trim().len() >= 32, "game credential too short");
        sqlx::query("INSERT INTO games(id,display_name,origin,credential_hash) VALUES($1,$2,$3,$4) ON CONFLICT(id) DO UPDATE SET display_name=excluded.display_name,origin=excluded.origin,credential_hash=excluded.credential_hash")
            .bind(&game.id).bind(&game.display_name).bind(&game.origin).bind(Sha256::digest(credential.trim().as_bytes()).to_vec()).execute(&db).await?;
    }
    let auth = auth::AuthState::from_env(
        db.clone(),
        config.public_origin.clone(),
        config
            .games
            .iter()
            .map(|g| (g.origin.clone(), g.id.clone()))
            .collect(),
    )?;
    auth.initialize_keys()
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    let key_refresh = auth.start_key_refresh();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let state = AppState {
        db,
        auth,
        config: config.clone(),
        queue: Arc::new(Mutex::new(Matchmaker::default())),
        shutdown: shutdown_rx.clone(),
    };
    let origins = config
        .games
        .iter()
        .map(|g| g.origin.parse::<HeaderValue>())
        .collect::<Result<Vec<_>, _>>()?;
    let cors = CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::HeaderName::from_static("last-event-id"),
        ]);
    // Cookie routes perform their own exact accounts-origin checks and are outside CORS.
    let public = http::public_routes()
        .layer(cors)
        .with_state(state.clone())
        .merge(auth::router(state.auth.clone()).layer(
            tower_http::timeout::TimeoutLayer::with_status_code(
                axum::http::StatusCode::REQUEST_TIMEOUT,
                Duration::from_secs(20),
            ),
        ))
        .nest_service("/static", ServeDir::new("server/static"))
        .fallback_service(ServeDir::new("server/static"))
        // Without this, browsers guess a lifetime and mix old CSS with new HTML.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .layer(TraceLayer::new_for_http().make_span_with(request_span));
    let internal = http::internal_routes()
        .with_state(state.clone())
        .layer(TraceLayer::new_for_http().make_span_with(request_span));
    let public_listener = tokio::net::TcpListener::bind(config.public_bind).await?;
    let internal_listener = tokio::net::TcpListener::bind(config.internal_bind).await?;
    let tick_state = state.clone();
    let mut tick_shutdown = shutdown_rx.clone();
    let worker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        let mut count = 0u32;
        loop {
            tokio::select! {
                _=async { let _ = tick_shutdown.wait_for(|stopping| *stopping).await; }=>break,
                _=interval.tick()=>{
                    if let Err(error)=accounts_server::matchmaking::tick(&tick_state).await{tracing::error!(?error,"matchmaking tick failed");}
                    count+=1;
                    if count.is_multiple_of(60)
                        && let Err(error)=accounts_server::legacy::purge(&tick_state.db).await{
                            tracing::error!(?error,"legacy hash purge failed");
                    }
                    if count.is_multiple_of(3600)
                        && let Err(error)=accounts_server::admin::maintenance(&tick_state).await{
                            tracing::error!(?error,"retention maintenance failed");
                    }
                }
            }
        }
    });
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("install SIGTERM handler");
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=terminate.recv()=>{}}
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = shutdown_tx.send(true);
    });
    let mut pub_shutdown = shutdown_rx.clone();
    let mut int_shutdown = shutdown_rx;
    tracing::info!(public=%config.public_bind,internal=%config.internal_bind,"accounts listeners ready");
    tokio::try_join!(
        axum::serve(
            public_listener,
            public.into_make_service_with_connect_info::<std::net::SocketAddr>()
        )
        .with_graceful_shutdown(async move {
            let _ = pub_shutdown.wait_for(|stopping| *stopping).await;
        }),
        axum::serve(
            internal_listener,
            internal.into_make_service_with_connect_info::<std::net::SocketAddr>()
        )
        .with_graceful_shutdown(async move {
            let _ = int_shutdown.wait_for(|stopping| *stopping).await;
        })
    )?;
    worker.await?;
    key_refresh.abort();
    Ok(())
}
