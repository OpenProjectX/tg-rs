#![forbid(unsafe_code)]
mod auth;
mod bots;
mod directory;
mod metrics;
mod negotiation;
mod notify;
mod ntfy;
mod platform;
mod push;
mod registration;
mod rpc;
mod tcp;
mod wire;
mod workspace;

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    env,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::signal::unix::{SignalKind, signal};
use tower_http::timeout::TimeoutLayer;

struct App {
    delivery: registration::Delivery,
    tcp_port: Option<u16>,
    db: PgPool,
    rsa: Option<openssl::rsa::Rsa<openssl::pkey::Private>>,
    files: Option<Box<dyn object_store::ObjectStore>>,
    secret: [u8; 32],
    idp: auth::Backend,
    slots: tokio::sync::Semaphore,
    transfers: tokio::sync::Semaphore,
    waiting: tokio::sync::Semaphore,
    hints: notify::Hints,
    ntfy: Option<ntfy::Broker>,
    streams: Arc<tokio::sync::Semaphore>,
    shutdown: tokio::sync::watch::Sender<bool>,
}
type Shared = Arc<App>;
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[derive(Debug)]
enum Error {
    Denied,
    Bad,
    Busy,
    Limit,
    Rpc(i32, &'static str),
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(code=?e.as_database_error().and_then(|d|d.code()),"database request failed");
        Self::Busy
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Denied => StatusCode::UNAUTHORIZED,
            Self::Rpc(420, _) => StatusCode::TOO_MANY_REQUESTS,
            Self::Limit => StatusCode::TOO_MANY_REQUESTS,
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_REQUEST,
        }
        .into_response()
    }
}
async fn ready(
    axum::extract::State(app): axum::extract::State<Shared>,
) -> Result<StatusCode, Error> {
    let writable: bool = sqlx::query_scalar(
        "SELECT NOT pg_is_in_recovery() AND current_setting('transaction_read_only')='off'",
    )
    .fetch_one(&app.db)
    .await?;
    if writable {
        Ok(StatusCode::OK)
    } else {
        Err(Error::Busy)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let args: Vec<_> = env::args().skip(1).collect();
    let db = PgPoolOptions::new()
        .max_connections(32)
        .acquire_timeout(Duration::from_secs(3))
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query(
                    "SELECT set_config('statement_timeout','5s',false),
                 set_config('lock_timeout','2s',false),
                 set_config('idle_in_transaction_session_timeout','10s',false)",
                )
                .execute(c)
                .await?;
                Ok(())
            })
        })
        .connect(&env::var("DATABASE_URL")?)
        .await?;
    if args.first().is_some_and(|a| a == "migrate") {
        sqlx::migrate!().run(&db).await?;
        return Ok(());
    }
    sqlx::query(
        "SELECT (SELECT count(*) FROM bots WHERE false),(SELECT count(*) FROM thread_state WHERE false),d.key_id,a.send_window,a.directory_active,t.pts,p.due,p.provider,p.last_wake,f.parts FROM devices d LEFT JOIN push_devices p ON p.device=d.key_id LEFT JOIN files f ON false JOIN accounts a ON a.id=d.owner_id LEFT JOIN timeline t ON t.owner_id=a.id LIMIT 0",
    )
    .execute(&db)
    .await
    .context("run tg-rs migrate first")?;
    if let [cmd, id] = args.as_slice()
        && (cmd == "disable" || cmd == "enable")
    {
        let id: i64 = id.parse()?;
        let mut tx = db.begin().await?;
        ensure!(
            sqlx::query("UPDATE accounts SET enabled=$2,generation=generation+1 WHERE id=$1")
                .bind(id)
                .bind(cmd == "enable")
                .execute(&mut *tx)
                .await?
                .rows_affected()
                == 1,
            "unknown account"
        );
        sqlx::query("INSERT INTO audit(account_id,action) VALUES($1,$2)")
            .bind(id)
            .bind(cmd)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    let (community, role) = platform::config()?;
    if args.first().is_some_and(|cmd| cmd == "app-policy") {
        return bots::operator::apply(&db, &args[1..]).await;
    }
    if platform::administer(&db, &args).await? {
        return Ok(());
    }
    if let [cmd, handle] = args.as_slice()
        && cmd == "invite"
    {
        ensure!(community, "only for TG_PROFILE=community");
        return platform::invite(&db, handle).await;
    }
    let mut secret = [0; 32];
    hex::decode_to_slice(env::var("TG_MASTER_KEY")?, &mut secret)?;
    ensure!(secret != [0; 32], "generate a random master key");
    if let [cmd, name] = args.as_slice()
        && cmd == "issue-local"
    {
        ensure!(
            env::var("TG_LOCAL_ONLY").as_deref() == Ok("1"),
            "requires TG_LOCAL_ONLY=1"
        );
        let result = auth::issue(&db, &secret, "local", name, name, now() + 900, 233)
            .await
            .map_err(|_| anyhow::anyhow!("could not issue device"))?;
        println!("{}", serde_json::to_string(&result)?);
        return Ok(());
    }
    ensure!(
        args.is_empty() || args == ["serve"],
        "expected migrate, serve, issue-local NAME, disable ID or enable ID"
    );
    let addr: std::net::SocketAddr = env::var("TG_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()?;
    let idp = if community {
        auth::Backend::Community
    } else if env::var("TG_LOCAL_ONLY").as_deref() == Ok("1") {
        ensure!(addr.ip().is_loopback(), "local mode requires loopback");
        auth::Backend::Local
    } else {
        match env::var("TG_AUTH").as_deref() {
            Ok("ldap") => auth::Backend::Ldap(directory::Directory::load()?),
            Ok("oidc") | Err(env::VarError::NotPresent) => {
                auth::Backend::Oidc(Box::new(auth::Provider::load()?))
            }
            _ => anyhow::bail!("TG_AUTH must be ldap or oidc"),
        }
    };
    let ntfy = ntfy::Broker::load()?;
    if role != platform::Role::Api {
        bots::worker(db.clone(), idp.issuer());
        push::start(db.clone(), ntfy.clone())?;
    }
    let (shutdown, _) = tokio::sync::watch::channel(false);
    if role != platform::Role::Api {
        let cleanup = db.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                if sqlx::query(
                    "DELETE FROM devices WHERE key_id IN (
                    SELECT key_id FROM devices WHERE expires_at<now()
                    ORDER BY expires_at LIMIT 1000 FOR UPDATE SKIP LOCKED)",
                )
                .execute(&cleanup)
                .await
                .is_err()
                {
                    tracing::warn!("device cleanup failed");
                }
            }
        });
    }
    let tcp = if let Ok(bind) = env::var("TG_TCP_BIND")
        && role != platform::Role::Worker
    {
        Some(tokio::net::TcpListener::bind(bind).await?)
    } else {
        None
    };
    let app = Arc::new(App {
        delivery: registration::Delivery::new(community)?,
        tcp_port: tcp
            .as_ref()
            .map(|l| l.local_addr().map(|a| a.port()))
            .transpose()?,
        db: db.clone(),
        files: workspace::storage()?,
        rsa: negotiation::load()?,
        ntfy,
        shutdown: shutdown.clone(),
        streams: Arc::new(tokio::sync::Semaphore::new(4096)),
        hints: notify::Hints::start(&db).await?,
        transfers: tokio::sync::Semaphore::new(8),
        waiting: tokio::sync::Semaphore::new(4096),
        secret,
        idp,
        slots: tokio::sync::Semaphore::new(128),
    });
    if role != platform::Role::Api {
        directory::start_sync(app.clone())?;
    }
    if role == platform::Role::Worker {
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()}
        shutdown.send_replace(true);
        db.close().await;
        return Ok(());
    }
    if let Some(socket) = tcp {
        tokio::spawn(tcp::serve(socket, app.clone()));
    }
    let router = Router::new()
        .route("/live", get(|| async { StatusCode::OK }))
        .route("/ready", get(ready))
        .route("/v1/session", post(auth::login))
        .route(
            "/v1/session/ldap",
            post(directory::login).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/api", post(wire::handle))
        .route("/metrics", get(metrics::metrics))
        .route("/v1/push/ntfy", get(ntfy::subscribe))
        .route(
            "/v1/session/code",
            post(registration::start).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/v1/session/verify",
            post(registration::verify).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/.well-known/openprojectx", get(platform::discovery))
        .route(
            "/v1/session/community",
            post(platform::login).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/v1/config", get(workspace::discovery))
        .route("/v1/rpc", post(workspace::mobile_rpc))
        .route("/v1/dialogs", get(workspace::dialogs))
        .route("/v1/rooms", post(workspace::create))
        .route(
            "/v1/chats/{peer}",
            get(workspace::history).post(workspace::send),
        )
        .route("/v1/chats/{peer}/read", post(workspace::mark))
        .route("/v1/logout", post(workspace::logout))
        .route("/v1/files/{id}", get(workspace::download))
        .route(
            "/v1/files",
            post(workspace::upload).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .layer(DefaultBodyLimit::max(24576))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(12),
        ))
        .route(
            "/{token}/{method}",
            get(bots::api)
                .post(bots::api)
                .layer::<_, std::convert::Infallible>(DefaultBodyLimit::max(9 * 1024 * 1024))
                .layer(TimeoutLayer::with_status_code(
                    StatusCode::REQUEST_TIMEOUT,
                    Duration::from_secs(60),
                )),
        )
        .route(
            "/file/{token}/{id}",
            get(bots::download).layer(TimeoutLayer::with_status_code(
                StatusCode::REQUEST_TIMEOUT,
                Duration::from_secs(50),
            )),
        )
        .layer(axum::middleware::map_response(
            |mut r: Response| async move {
                r.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                r
            },
        ))
        .layer(axum::middleware::from_fn(metrics::record))
        .with_state(app);
    // Opt in only behind a local reverse proxy. Each unit binds after schema
    // and provider validation and closes its listener on graceful shutdown.
    let listener = if env::var("TG_REUSE_PORT").as_deref() == Ok("1") {
        ensure!(addr.ip().is_loopback(), "shared port requires loopback");
        let socket = if addr.is_ipv4() {
            tokio::net::TcpSocket::new_v4()?
        } else {
            tokio::net::TcpSocket::new_v6()?
        };
        socket.set_reuseaddr(true)?;
        #[cfg(target_os = "linux")]
        socket.set_reuseport(true)?;
        socket.bind(addr)?;
        socket.listen(1024)?
    } else {
        tokio::net::TcpListener::bind(addr).await?
    };
    tracing::info!(%addr,"listening");
    let mut term = signal(SignalKind::terminate())?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()}
            shutdown.send_replace(true);
        })
        .await?;
    db.close().await;
    Ok(())
}
