//! A development shell: the same core and UI as the desktop app, served to a browser tab.
//! There is no audio here, and the API is open to anything on this machine that can reach the
//! port, so this is for building and testing, not for everyday use.
//!
//!     cargo run -p tincan-dev -- --data-dir /tmp/alice --port 4711

use std::{convert::Infallible, net::SocketAddr, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use axum::{
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{
        header::{HOST, ORIGIN},
        HeaderMap, StatusCode,
    },
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::Stream;
use serde_json::{json, Value};
use tincan_core::{next_event, NetMode, Session};
use tokio::sync::watch;
use tower_http::services::{ServeDir, ServeFile};

struct Shared {
    session: Session,
    /// Set when the server is stopping, so that event streams end and let it.
    stopping: watch::Sender<bool>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let mut data_dir = PathBuf::from("tincan-dev-data");
    let mut port = 4711u16;
    let mut dist = PathBuf::from("dist");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--data-dir" => data_dir = value()?.into(),
            "--port" => port = value()?.parse()?,
            "--dist" => dist = value()?.into(),
            other => anyhow::bail!("unknown argument {other}"),
        }
    }

    let shared = Arc::new(Shared {
        session: Session::new(data_dir, NetMode::Default, false),
        stopping: watch::channel(false).0,
    });
    // With a password set, the core starts when the page has given it.
    shared
        .session
        .start()
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    match shared.session.node() {
        Some(node) => println!(
            "Tincan dev client {} at http://localhost:{port}",
            node.id().fmt_short()
        ),
        None => println!("Tincan dev client (locked) at http://localhost:{port}"),
    }
    let stopping = shared.clone();
    axum::serve(listener, app(shared.clone(), dist))
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            // Open event streams would otherwise keep the server from ever finishing.
            stopping.stopping.send_replace(true);
        })
        .await?;
    shared.session.shutdown().await;
    Ok(())
}

fn app(shared: Arc<Shared>, dist: PathBuf) -> Router {
    Router::new()
        .route("/api/invoke/{cmd}", post(invoke))
        .route("/api/events", get(events))
        .fallback_service(ServeDir::new(&dist).fallback(ServeFile::new(dist.join("index.html"))))
        // Images are posted as base64 inside the JSON.
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn(local_only))
        .with_state(shared)
}

/// Whether `host` (a host name with or without a port) is this machine.
fn is_local(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        // An IPv6 address in brackets.
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

/// Whether a request came from a page of ours: addressed to this machine by name, and,
/// where the browser says which page is asking, from one served by this machine too.
fn allowed(headers: &HeaderMap) -> bool {
    let header = |name| {
        headers
            .get(name)
            .and_then(|h: &axum::http::HeaderValue| h.to_str().ok())
    };
    // Under another host name is how a page elsewhere reaches us by DNS rebinding.
    if !header(HOST).is_some_and(is_local) {
        return false;
    }
    // A page elsewhere that asks us directly says where it is from.
    match header(ORIGIN) {
        None => true,
        Some(origin) => origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .is_some_and(is_local),
    }
}

async fn local_only(req: Request, next: Next) -> Response {
    match allowed(req.headers()) {
        true => next.run(req).await,
        false => StatusCode::FORBIDDEN.into_response(),
    }
}

async fn invoke(
    State(shared): State<Arc<Shared>>,
    Path(cmd): Path<String>,
    Json(args): Json<Value>,
) -> Response {
    match shared.session.invoke(&cmd, args).await {
        Ok(value) => Json(value).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.message, "code": err.code })),
        )
            .into_response(),
    }
}

/// The core's events, from when it runs until it or the server stops. A page may listen
/// before the password has been given.
async fn events(
    State(shared): State<Arc<Shared>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = futures_util::stream::unfold(
        (shared.clone(), None, shared.stopping.subscribe()),
        |(shared, mut events, mut stopping)| async move {
            let next = async {
                if events.is_none() {
                    events = Some(shared.session.ready().await.subscribe());
                }
                let event = next_event(events.as_mut()?).await?;
                Some(Event::default().data(serde_json::to_string(&event).unwrap_or_default()))
            };
            let event = tokio::select! {
                event = next => event?,
                _ = stopping.wait_for(|stopping| *stopping) => return None,
            };
            Some((Ok(event), (shared, events, stopping)))
        },
    );
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn only_pages_of_this_machine_are_answered() {
        assert!(allowed(&headers(&[("host", "localhost:4711")])));
        assert!(allowed(&headers(&[
            ("host", "127.0.0.1:4711"),
            ("origin", "http://localhost:1420")
        ])));
        assert!(allowed(&headers(&[("host", "[::1]:4711")])));
        // No host, another name for us, or a page from elsewhere.
        assert!(!allowed(&headers(&[])));
        assert!(!allowed(&headers(&[("host", "evil.example:4711")])));
        assert!(!allowed(&headers(&[
            ("host", "localhost:4711"),
            ("origin", "https://evil.example")
        ])));
        assert!(!allowed(&headers(&[
            ("host", "localhost:4711"),
            ("origin", "null")
        ])));
        assert!(!allowed(&headers(&[("host", "localhost.evil.example")])));
    }
}
