//! What every shell does around a `Node`: start it, ask for the password first if the
//! data has one, answer commands, and hand on events. The desktop app and the dev server
//! both go through this, so they cannot come to behave differently.

use std::{path::PathBuf, sync::Mutex};

use serde_json::{json, Value};
use tokio::sync::{broadcast, watch};

use crate::{
    api::{self, ApiError},
    error::Code,
    node::{locked, Config, NetMode, Node},
    view::UiEvent,
};

pub struct Session {
    data_dir: PathBuf,
    net: NetMode,
    data_saver: bool,
    /// The running core, once there is one. `watch` so that a shell can wait for it.
    node: watch::Sender<Option<Node>>,
    /// One attempt to start at a time.
    starting: tokio::sync::Mutex<()>,
    /// Why the core is not running, if starting it failed for another reason than a
    /// missing password.
    failure: Mutex<Option<ApiError>>,
}

impl Session {
    pub fn new(data_dir: PathBuf, net: NetMode, data_saver: bool) -> Self {
        Self {
            data_dir,
            net,
            data_saver,
            node: watch::channel(None).0,
            starting: tokio::sync::Mutex::new(()),
            failure: Mutex::new(None),
        }
    }

    /// Starts the core if the data has no password. With one, it waits for `unlock`.
    pub async fn start(&self) -> Result<(), ApiError> {
        if locked(&self.data_dir)? {
            return Ok(());
        }
        self.spawn(None).await
    }

    async fn spawn(&self, password: Option<String>) -> Result<(), ApiError> {
        let _one = self.starting.lock().await;
        if self.node.borrow().is_some() {
            return Ok(());
        }
        let started = Node::spawn(Config {
            data_dir: self.data_dir.clone(),
            net: self.net.clone(),
            data_saver: self.data_saver,
            password,
        })
        .await;
        match started {
            Ok(node) => {
                *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.node.send_replace(Some(node));
                Ok(())
            }
            Err(err) => {
                let err = ApiError::from(err);
                if err.code != Code::BadPassword.as_str() && err.code != Code::Locked.as_str() {
                    *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(err.clone());
                }
                Err(err)
            }
        }
    }

    /// The running core, if it has been started.
    pub fn node(&self) -> Option<Node> {
        self.node.borrow().clone()
    }

    /// Resolves once the core runs, with it.
    pub async fn ready(&self) -> Node {
        let mut rx = self.node.subscribe();
        loop {
            if let Some(node) = rx.borrow_and_update().clone() {
                return node;
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Answers a command: `locked` and `unlock` itself, everything else through the core.
    pub async fn invoke(&self, cmd: &str, args: Value) -> Result<Value, ApiError> {
        match cmd {
            "locked" => {
                if self.node().is_some() {
                    return Ok(json!(false));
                }
                // Not locked and not running: starting failed, and this is why.
                match locked(&self.data_dir)? {
                    true => Ok(json!(true)),
                    false => Err(self.not_running()),
                }
            }
            "unlock" => {
                let password = args
                    .get("password")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.spawn(Some(password)).await?;
                Ok(Value::Null)
            }
            _ => match self.node() {
                Some(node) => api::dispatch(&node, cmd, args).await,
                None => Err(self.not_running()),
            },
        }
    }

    fn not_running(&self) -> ApiError {
        if let Some(err) = self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return err;
        }
        ApiError {
            code: Code::Locked.as_str(),
            message: "locked: the password is needed".into(),
        }
    }

    /// Stops the core, if it runs.
    pub async fn shutdown(&self) {
        let node = self.node.send_replace(None);
        if let Some(node) = node {
            node.shutdown().await;
        }
    }
}

/// The next event for the interface, or `None` when the core has stopped. A listener
/// that fell too far behind to be sent everything is told to fetch it all again.
pub async fn next_event(events: &mut broadcast::Receiver<UiEvent>) -> Option<UiEvent> {
    match events.recv().await {
        Ok(UiEvent::Closed) | Err(broadcast::error::RecvError::Closed) => None,
        Ok(event) => Some(event),
        Err(broadcast::error::RecvError::Lagged(_)) => Some(UiEvent::Resync),
    }
}
