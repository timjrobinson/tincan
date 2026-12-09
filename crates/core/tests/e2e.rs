//! Several clients in one process, talking over loopback.

use std::{future::Future, path::Path, time::Duration};

use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node, RoomView};

async fn node(dir: &Path, lookup: &MemoryLookup, name: &str) -> Node {
    if std::env::var("TINCAN_TEST_LOG").is_ok() {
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

fn png(fill: u8, len: usize) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.resize(len, fill);
    data
}

/// The newest message in the room's text channel, if it carries an image: its hash and
/// whether the bytes are here.
fn last_image(node: &Node, id: &str) -> Option<(String, bool)> {
    let ch = channel(node, id, ChannelKind::Text);
    let last = node.messages(id, ch, None, 1).unwrap().pop()?;
    last.image.map(|i| (i.hash, i.available))
}

#[tokio::test(flavor = "multi_thread")]
async fn images_reach_everyone() {
    let lookup = MemoryLookup::new();
    let (da, db, dc) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = node(da.path(), &lookup, "Alice").await;
    let b = node(db.path(), &lookup, "Bob").await;
    let code = a.create_room("Pictures").await.unwrap().id;
    let general = channel(&a, &code, ChannelKind::Text);
    join(&a, &b, &code).await;

    // Bigger than one frame, so it has to travel as a stream.
    let picture = png(7, 3 * 1024 * 1024);
    assert!(a.send_image(&code, general, b"not a picture", 1, 1, "").is_err());
    tokio::time::sleep(Duration::from_millis(5)).await;
    a.send_image(&code, general, &picture, 640, 480, "look").unwrap();
    let (hash, here) = last_image(&a, &code).unwrap();
    assert!(here);
    eventually("the image to reach Bob", || async {
        last_image(&b, &code) == Some((hash.clone(), true))
    })
    .await;
    let (mime, data) = b.image(&code, &hash).await.unwrap();
    assert_eq!(mime, "image/png");
    assert!(data == picture);
    assert_eq!(texts(&b, &code).last().unwrap(), "text:look");

    // Someone who joins later gets it from a member, with the owner gone.
    let c = node(dc.path(), &lookup, "Carol").await;
    join(&a, &c, &code).await;
    eventually("Carol to connect to Bob", || async {
        room(&c, &code).members.iter().filter(|m| m.online).count() == 3
    })
    .await;
    a.shutdown().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = png(9, 50_000);
    b.send_image(&code, general, &second, 10, 10, "").unwrap();
    eventually("both images to reach Carol", || async {
        last_image(&c, &code).is_some_and(|(_, here)| here)
            && c.image(&code, &hash).await.is_ok()
    })
    .await;
    assert!(c.image(&code, &last_image(&c, &code).unwrap().0).await.unwrap().1 == second);

    // Leaving takes the files with it.
    c.leave_room(&code).await.unwrap();
    assert_eq!(std::fs::read_dir(dc.path().join("images")).unwrap().count(), 0);
    for n in [b, c] {
        n.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_person_several_devices() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..5).map(|_| tempfile::tempdir().unwrap()).collect();
    let pc = node(dirs[0].path(), &lookup, "Alice").await;
    let bob = node(dirs[1].path(), &lookup, "Bob").await;
    let code = pc.create_room("Friends").await.unwrap().id;
    let general = channel(&pc, &code, ChannelKind::Text);
    join(&pc, &bob, &code).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    pc.send_message(&code, general, "from the pc").unwrap();

    // A fresh phone, shown a code by the PC, becomes Alice and lands in her rooms.
    let phone = Node::spawn(Config {
        data_dir: dirs[2].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
    })
    .await
    .unwrap();
    assert!(phone.link_join("nonsense").await.is_err());
    let link = pc.link_start().unwrap();
    phone.link_join(&link).await.unwrap();
    assert!(phone.link_join(&link).await.is_err());
    assert_eq!(phone.person(), pc.id());
    assert_ne!(phone.id(), pc.id());
    assert_eq!(phone.state().me.name.as_deref(), Some("Alice"));
    assert_eq!(pc.state().me.devices, 2);
    eventually("the phone to be let into the room", || async {
        phone.state().rooms.iter().any(|r| r.id == code && r.status == "joined")
            && texts(&phone, &code).last().is_some_and(|t| t == "text:from the pc")
    })
    .await;
    assert!(room(&phone, &code).mine && !room(&phone, &code).is_owner);

    // What it writes is Alice's, and she is still one member.
    eventually("the phone to be able to post", || async {
        phone.send_message(&code, general, "from the phone").is_ok()
    })
    .await;
    eventually("Bob to hear the phone", || async {
        texts(&bob, &code).last().is_some_and(|t| t == "text:from the phone")
    })
    .await;
    let ch = channel(&bob, &code, ChannelKind::Text);
    let last = bob.messages(&code, ch, None, 1).unwrap().pop().unwrap();
    assert_eq!(last.author, pc.id().to_string());
    let r = room(&bob, &code);
    assert_eq!(r.members.len(), 2);
    assert_eq!(r.members.iter().find(|m| m.is_owner).unwrap().devices, 2);
    assert_eq!(
        texts(&bob, &code).iter().filter(|t| *t == "system:joined").count(),
        2
    );

    // A rename on one device shows everywhere, and the other device takes it on.
    phone.set_name("Alicia").unwrap();
    eventually("the rename to spread", || async {
        room(&bob, &code).members.iter().any(|m| m.name == "Alicia")
            && pc.state().me.name.as_deref() == Some("Alicia")
    })
    .await;

    // A room made later on one device appears on the other.
    let second = pc.create_room("Second").await.unwrap().id;
    eventually("the new room to appear on the phone", || async {
        phone.state().rooms.iter().any(|r| r.id == second && r.status == "joined")
    })
    .await;
    // Leaving a room the PC owns from the phone does not delete it: the phone comes back.
    phone.leave_room(&second).await.unwrap();
    eventually("the phone to be back in the room its PC owns", || async {
        phone.state().rooms.iter().any(|r| r.id == second && r.status == "joined")
    })
    .await;
    assert!(pc.state().rooms.iter().any(|r| r.id == second));

    // It works the other way round too: Bob started here, and links a second device. The
    // owner is not asked, because the room already knows Bob.
    let bob2 = Node::spawn(Config {
        data_dir: dirs[3].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
    })
    .await
    .unwrap();
    bob2.link_join(&bob.link_start().unwrap()).await.unwrap();
    eventually("Bob's second device to be let in", || async {
        bob2.state().rooms.iter().any(|r| r.id == code && r.status == "joined")
            && texts(&bob2, &code) == texts(&pc, &code)
    })
    .await;
    assert!(room(&pc, &code).join_requests.is_empty());
    assert_eq!(room(&pc, &code).members.len(), 2);
    // Bob leaving on one device leaves on the other.
    let third = bob.create_room("Bob's").await.unwrap().id;
    eventually("Bob's room to reach his second device", || async {
        bob2.state().rooms.iter().any(|r| r.id == third && r.status == "joined")
    })
    .await;

    // Removing a person removes every device of theirs, with one notice.
    pc.remove_member(&code, &bob.id().to_string()).unwrap();
    eventually("both of Bob's devices to be out", || async {
        room(&bob, &code).status == "removed" && room(&bob2, &code).status == "removed"
    })
    .await;
    eventually("the phone to see one removal", || async {
        let all = texts(&phone, &code);
        all.iter().filter(|t| *t == "system:removed").count() == 1
            && room(&phone, &code).members.iter().filter(|m| m.active).count() == 1
    })
    .await;

    // Asking again from one device brings the other back with it.
    let me = bob.id().to_string();
    bob.join_room(&code).await.unwrap();
    eventually("both requests to reach the owner", || async {
        room(&pc, &code).join_requests.len() == 2
    })
    .await;
    pc.approve_join(&code, &me).unwrap();
    eventually("both of Bob's devices to be back", || async {
        room(&bob, &code).status == "joined"
            && room(&bob2, &code).status == "joined"
            && room(&pc, &code).join_requests.is_empty()
    })
    .await;

    // Still the same after a restart.
    phone.shutdown().await;
    drop(phone);
    let phone = node(dirs[2].path(), &lookup, "unused").await;
    assert_eq!(phone.person(), pc.id());
    assert_eq!(phone.state().me.name.as_deref(), Some("Alicia"));
    eventually("the phone to reconnect", || async {
        room(&phone, &code).members.iter().filter(|m| m.online).count() == 2
    })
    .await;

    for n in [pc, bob, phone, bob2] {
        n.shutdown().await;
    }
}
