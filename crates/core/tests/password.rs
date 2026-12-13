//! The optional password.

mod common;

#[allow(unused_imports)]
use common::*;
#[allow(unused_imports)]
use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node};

#[tokio::test(flavor = "multi_thread")]
async fn a_password_is_asked_for_at_start() {
    let lookup = MemoryLookup::new();
    let dir = tempfile::tempdir().unwrap();
    let start = |password: Option<&str>| {
        Client::spawn(Config {
            data_dir: dir.path().to_path_buf(),
            net: NetMode::Local(lookup.clone()),
            data_saver: false,
            password: password.map(str::to_string),
        })
    };
    let a = node(dir.path(), &lookup, "Alice").await;
    let id = a.id();
    let code = a.create_room("Friends").await.unwrap().id;
    assert!(!tincan_core::locked(dir.path()).unwrap());
    a.set_password(None, Some("hunter2")).await.unwrap();
    assert!(a.has_password().unwrap());
    // Changing it takes the current one.
    assert!(a.set_password(Some("nope"), Some("other")).await.is_err());
    a.shutdown().await;
    drop(a);

    assert!(tincan_core::locked(dir.path()).unwrap());
    assert!(start(None).await.is_err());
    assert!(start(Some("nope")).await.is_err());
    let a = start(Some("hunter2")).await.unwrap();
    // The same device, still holding its chatroom's key.
    assert_eq!(a.id(), id);
    assert!(room(&a, &code).is_owner);
    a.create_channel(&code, ChannelKind::Text, "still-mine")
        .await
        .unwrap();
    a.set_password(Some("hunter2"), None).await.unwrap();
    a.shutdown().await;
    drop(a);
    assert!(!tincan_core::locked(dir.path()).unwrap());
    let a = start(None).await.unwrap();
    assert_eq!(a.id(), id);
}
