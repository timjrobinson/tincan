//! A development shell: the same core and UI as the desktop app, served to a browser tab.
//! There is no audio here, and the API is open to anything on this machine that can reach the
//! port, so this is for building and testing, not for everyday use.
//!
//!     cargo run -p tincan-dev -- --data-dir /tmp/alice --port 4711

use std::{convert::Infallible, net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result};
use axum::{
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header::HOST, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::{Stream, StreamExt};
use tincan_core::{Config, NetMode, Node};
use serde_json::{json, Value};
use tokio_stream::wrappers::BroadcastStream;
use tower_http::services::{ServeDir, ServeFile};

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

    let node = Node::spawn(Config {
        data_dir,
        net: NetMode::Default,
        data_saver: false,
    })
    .await?;
    let app = Router::new()
        .route("/api/invoke/{cmd}", post(invoke))
        .route("/api/events", get(events))
        .fallback_service(ServeDir::new(&dist).fallback(ServeFile::new(dist.join("index.html"))))
        // Images are posted as base64 inside the JSON.
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn(local_only))
        .with_state(node.clone());
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("Tincan dev client {} at http://localhost:{port}", node.id().fmt_short());
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    node.shutdown().await;
    Ok(())
}

/// Refuses requests that arrived under some other host name, which is how a web page
/// elsewhere would have to reach us.
async fn local_only(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    if matches!(name, "localhost" | "127.0.0.1") {
        next.run(req).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn invoke(
    State(node): State<Node>,
    Path(cmd): Path<String>,
    Json(args): Json<Value>,
) -> Response {
    match tincan_core::dispatch(&node, &cmd, args).await {
        Ok(value) => Json(value).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{err:#}") })),
        )
            .into_response(),
    }
}

async fn events(State(node): State<Node>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = BroadcastStream::new(node.subscribe()).map(|item| {
        Ok(match item {
            Ok(event) => Event::default().data(serde_json::to_string(&event).unwrap_or_default()),
            // Fell behind: tell the page to fetch everything again.
            Err(_) => Event::default().data(r#"{"type":"resync"}"#),
        })
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}
