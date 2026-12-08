//! Several clients in one process, talking over loopback.

use std::{future::Future, path::Path, time::Duration};

use opengc_core::{ChannelKind, Config, MemoryLookup, NetMode, Node, RoomView};

async fn node(dir: &Path, lookup: &MemoryLookup, name: &str) -> Node {
    if std::env::var("OPENGC_TEST_LOG").is_ok() {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .try_init();
    }
    let node = Node::spawn(Config {
        data_dir: dir.to_path_buf(),
        net: NetMode::Local(lookup.clone()),
    })
    .await
    .unwrap();
    if node.state().me.name.is_none() {
        node.set_name(name).unwrap();
    }
    node
}

async fn eventually<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..400 {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn room(node: &Node, id: &str) -> RoomView {
    node.state()
        .rooms
        .into_iter()
        .find(|r| r.id == id)
        .expect("room")
}

fn channel(node: &Node, id: &str, kind: ChannelKind) -> u32 {
    room(node, id)
        .channels
        .iter()
        .find(|c| c.kind == kind)
        .expect("channel")
        .id
}

fn texts(node: &Node, id: &str) -> Vec<String> {
    let Some(r) = node.state().rooms.into_iter().find(|r| r.id == id) else {
        return vec![];
    };
    let Some(ch) = r.channels.iter().find(|c| c.kind == ChannelKind::Text) else {
        return vec![];
    };
    node.messages(id, ch.id, None, 500)
        .unwrap()
        .into_iter()
        .map(|m| format!("{}:{}", m.kind, m.text))
        .collect()
}

/// Asks to join and has the owner approve.
async fn join(owner: &Node, joiner: &Node, code: &str) {
    let pending = joiner.join_room(code).await.unwrap();
    assert_eq!(pending.status, "pending");
    let me = joiner.id().to_string();
    eventually("join request to reach the owner", || async {
        room(owner, code).join_requests.iter().any(|r| r.id == me)
    })
    .await;
    owner.approve_join(code, &me).unwrap();
    eventually("joiner to be admitted and synced", || async {
        let r = room(joiner, code);
        r.status == "joined" && r.members.iter().any(|m| m.id == me) && !r.channels.is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_between_three_friends() {
    let lookup = MemoryLookup::new();
    let (da, db, dc) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = node(da.path(), &lookup, "Alice").await;
    let b = node(db.path(), &lookup, "Bob").await;
    let c = node(dc.path(), &lookup, "Carol").await;

    let created = a.create_room("Friends").await.unwrap();
    let code = created.id.clone();
    assert!(created.is_owner);
    assert_eq!(created.channels.len(), 2);
    let general = channel(&a, &code, ChannelKind::Text);
    // Messages are ordered by timestamp, so keep these off the same millisecond.
    tokio::time::sleep(Duration::from_millis(5)).await;
    a.send_message(&code, general, "first").unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    // Nobody gets in, or can post, without the owner's say-so.
    let pending = b.join_room(&code).await.unwrap();
    assert_eq!(pending.status, "pending");
    eventually("pending room to learn its name", || async {
        room(&b, &code).name == "Friends"
    })
    .await;
    assert!(room(&b, &code).channels.is_empty());
    assert!(b.send_message(&code, general, "sneaky").is_err());
    join(&a, &b, &code).await;

    eventually("history to reach Bob", || async {
        texts(&b, &code) == ["system:joined", "text:first", "system:joined"]
    })
    .await;
    b.send_message(&code, general, "hi from bob").unwrap();
    eventually("Bob's message to reach Alice", || async {
        texts(&a, &code).last().is_some_and(|t| t == "text:hi from bob")
    })
    .await;
    let r = room(&a, &code);
    assert_eq!(r.members.len(), 2);
    assert!(r.members.iter().all(|m| m.online));
    assert!(r.join_requests.is_empty());

    // A third member connects to both of the others and gets everything.
    join(&a, &c, &code).await;
    eventually("Carol to see the whole history", || async {
        texts(&c, &code).len() == 5
    })
    .await;
    eventually("full mesh", || async {
        [&a, &b, &c].iter().all(|n| {
            let r = room(n, &code);
            r.members.len() == 3 && r.members.iter().all(|m| m.online)
        })
    })
    .await;

    // Names follow profile changes.
    c.set_name("Caz").unwrap();
    eventually("rename to spread", || async {
        room(&b, &code).members.iter().any(|m| m.name == "Caz")
    })
    .await;

    // Members sync with each other while the owner is away, and the owner catches up later.
    a.shutdown().await;
    drop(a);
    eventually("Alice to show as offline", || async {
        room(&b, &code).members.iter().filter(|m| m.online).count() == 2
    })
    .await;
    b.send_message(&code, general, "while alice was out").unwrap();
    eventually("Carol to hear Bob directly", || async {
        texts(&c, &code).last().is_some_and(|t| t == "text:while alice was out")
    })
    .await;
    let a = node(da.path(), &lookup, "Alice").await;
    eventually("Alice to catch up after restarting", || async {
        texts(&a, &code).last().is_some_and(|t| t == "text:while alice was out")
    })
    .await;
    assert!(room(&a, &code).is_owner);
    assert_eq!(texts(&a, &code), texts(&b, &code));
    assert_eq!(texts(&a, &code), texts(&c, &code));

    // Voice: frames reach people in the same channel, and nobody else.
    let voice = channel(&a, &code, ChannelKind::Voice);
    let mut heard_b = b.take_voice_receiver().unwrap();
    let mut heard_c = c.take_voice_receiver().unwrap();
    a.voice_join(&code, voice).unwrap();
    b.voice_join(&code, voice).unwrap();
    eventually("voice presence to spread", || async {
        room(&c, &code).voice.len() == 2 && room(&a, &code).voice.len() == 2
    })
    .await;
    let alice = a.id();
    let mut heard = false;
    for _ in 0..200 {
        a.voice_send(b"opus-frame");
        tokio::time::sleep(Duration::from_millis(20)).await;
        if let Ok(p) = heard_b.try_recv() {
            assert_eq!(p.peer, alice);
            assert_eq!(&p.data[..], b"opus-frame");
            heard = true;
            break;
        }
    }
    assert!(heard, "Bob never heard Alice");
    assert!(heard_c.try_recv().is_err());
    a.voice_set_muted(true);
    eventually("mute to show", || async {
        room(&b, &code).voice.iter().any(|v| v.id == alice.to_string() && v.muted)
    })
    .await;
    a.voice_leave();
    eventually("Alice to leave voice", || async {
        room(&b, &code).voice.len() == 1
    })
    .await;

    // Removal: the owner's word is final and reaches everyone, including the one removed.
    a.remove_member(&code, &c.id().to_string()).unwrap();
    eventually("Carol to learn she was removed", || async {
        room(&c, &code).status == "removed"
    })
    .await;
    assert!(c.send_message(&code, general, "still here?").is_err());
    eventually("Bob to see Carol gone", || async {
        let r = room(&b, &code);
        r.members.iter().filter(|m| m.active).count() == 2
            && texts(&b, &code).last().is_some_and(|t| t == "system:removed")
    })
    .await;

    // She can ask again, starting clean, and picks her own history back up.
    join(&a, &c, &code).await;
    eventually("Carol to be back with the full history", || async {
        texts(&c, &code) == texts(&a, &code)
    })
    .await;
    eventually("Carol to be able to post again", || async {
        c.send_message(&code, general, "back").is_ok()
    })
    .await;
    eventually("everyone to agree", || async {
        let want = texts(&c, &code);
        want.last().is_some_and(|t| t == "text:back")
            && texts(&a, &code) == want
            && texts(&b, &code) == want
    })
    .await;

    for n in [a, b, c] {
        n.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_request_stays_out() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = node(da.path(), &lookup, "Alice").await;
    let b = node(db.path(), &lookup, "Mallory").await;
    let code = a.create_room("Private").await.unwrap().id;
    let general = channel(&a, &code, ChannelKind::Text);
    a.send_message(&code, general, "secret").unwrap();

    b.join_room(&code).await.unwrap();
    let them = b.id().to_string();
    eventually("request to arrive", || async {
        room(&a, &code).join_requests.len() == 1
    })
    .await;
    a.deny_join(&code, &them).unwrap();
    eventually("denial to arrive", || async {
        room(&b, &code).status == "denied"
    })
    .await;
    assert!(texts(&b, &code).is_empty());
    assert_eq!(room(&a, &code).members.len(), 1);
    assert!(room(&a, &code).join_requests.is_empty());

    b.leave_room(&code).await.unwrap();
    assert!(b.state().rooms.is_empty());
    a.shutdown().await;
    b.shutdown().await;
}
