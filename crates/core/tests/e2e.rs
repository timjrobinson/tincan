//! Several clients in one process, talking over loopback.

use std::{future::Future, path::Path, time::Duration};

use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node, RoomView};

async fn node(dir: &Path, lookup: &MemoryLookup, name: &str) -> Node {
    node_with(dir, lookup, name, false).await
}

async fn node_with(dir: &Path, lookup: &MemoryLookup, name: &str, data_saver: bool) -> Node {
    if std::env::var("TINCAN_TEST_LOG").is_ok() {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .try_init();
    }
    let node = Node::spawn(Config {
        data_dir: dir.to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver,
        password: None,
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
    owner.approve_join(code, &me).await.unwrap();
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
    a.remove_member(&code, &c.id().to_string(), false).await.unwrap();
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
    a.deny_join(&code, &them).await.unwrap();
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

/// Something with the header of a PNG of the given size, padded out to `len` bytes.
fn png_sized(width: u32, height: u32, fill: u8, len: usize) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.resize(len.max(data.len()), fill);
    data
}

fn png(fill: u8, len: usize) -> Vec<u8> {
    png_sized(640, 480, fill, len)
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
    assert!(a.send_image(&code, general, b"not a picture", 1, 1, "", &[]).is_err());
    tokio::time::sleep(Duration::from_millis(5)).await;
    a.send_image(&code, general, &picture, 640, 480, "look", &[]).unwrap();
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
    b.send_image(&code, general, &second, 10, 10, "", &[]).unwrap();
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
        data_saver: false,
        password: None,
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
        data_saver: false,
        password: None,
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
    pc.remove_member(&code, &bob.id().to_string(), false).await.unwrap();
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
    pc.approve_join(&code, &me).await.unwrap();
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

/// The newest message's image, in full.
fn last_picture(node: &Node, id: &str) -> Option<tincan_core::ImageView> {
    let ch = channel(node, id, ChannelKind::Text);
    node.messages(id, ch, None, 1).unwrap().pop()?.image
}

#[tokio::test(flavor = "multi_thread")]
async fn spam_is_kept_in_check() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let a = node(dirs[0].path(), &lookup, "Alice").await;
    let b = node(dirs[1].path(), &lookup, "Bob").await;
    let c = node(dirs[2].path(), &lookup, "Mallory").await;
    let code = a.create_room("Friends").await.unwrap().id;
    let general = channel(&a, &code, ChannelKind::Text);
    join(&a, &b, &code).await;
    join(&a, &c, &code).await;
    eventually("full mesh", || async {
        [&a, &b, &c]
            .iter()
            .all(|n| room(n, &code).members.iter().filter(|m| m.online).count() == 3)
    })
    .await;

    // A client only posts so fast, however hard it is pushed.
    let sent = (0..40)
        .filter(|i| c.send_message(&code, general, &format!("spam {i}")).is_ok())
        .count();
    assert!((5..=12).contains(&sent), "{sent} messages went out at once");
    eventually("the burst to reach Alice", || async {
        texts(&a, &code).iter().filter(|t| t.starts_with("text:spam")).count() == sent
    })
    .await;

    // Bob ignores Mallory: nothing more of hers is taken in, by text or by picture. Alice
    // still gets it.
    let before = texts(&b, &code).len();
    let mallory = c.id().to_string();
    b.set_settings(serde_json::json!({ "ignored": [mallory] })).unwrap();
    assert!(b.set_settings(serde_json::json!({ "nonsense": 1 })).is_err());
    tokio::time::sleep(Duration::from_millis(2100)).await;
    c.send_message(&code, general, "can you hear me").unwrap();
    c.send_image(&code, general, &png(3, 20_000), 640, 480, "", &[]).unwrap();
    eventually("Alice to get both", || async {
        last_image(&a, &code).is_some_and(|(_, here)| here)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(texts(&b, &code).len(), before);
    assert_eq!(std::fs::read_dir(dirs[1].path().join("images")).unwrap().count(), 0);
    // Changing his mind brings it all in.
    b.set_settings(serde_json::json!({ "ignored": [] })).unwrap();
    eventually("Bob to catch up on what he ignored", || async {
        texts(&b, &code) == texts(&a, &code) && last_image(&b, &code).is_some_and(|(_, here)| here)
    })
    .await;

    // The owner removes her and everything she wrote, for everyone.
    a.remove_member(&code, &mallory, true).await.unwrap();
    eventually("her messages to be gone everywhere", || async {
        [&a, &b].iter().all(|n| {
            let all = texts(n, &code);
            all.last().is_some_and(|t| t == "system:removed")
                && !all.iter().any(|t| t.contains("spam") || t.contains("hear me"))
        })
    })
    .await;
    eventually("her picture to be deleted too", || async {
        [0, 1]
            .iter()
            .all(|i| std::fs::read_dir(dirs[*i].path().join("images")).unwrap().count() == 0)
    })
    .await;
    eventually("Mallory to be out", || async {
        room(&c, &code).status == "removed"
    })
    .await;
    // The log still works for those left.
    tokio::time::sleep(Duration::from_millis(5)).await;
    b.send_message(&code, general, "quiet again").unwrap();
    eventually("Alice to hear Bob", || async {
        texts(&a, &code).last().is_some_and(|t| t == "text:quiet again")
    })
    .await;

    // She asks to come back and is declined. After that she is not put to the owner again.
    c.join_room(&code).await.unwrap();
    eventually("her request to arrive", || async {
        room(&a, &code).join_requests.len() == 1
    })
    .await;
    a.deny_join(&code, &mallory).await.unwrap();
    eventually("the answer to reach her", || async {
        room(&c, &code).status == "denied"
    })
    .await;
    assert_eq!(room(&a, &code).declined, 1);
    c.join_room(&code).await.unwrap();
    eventually("her second try to be turned away", || async {
        room(&c, &code).status == "denied"
    })
    .await;
    assert!(room(&a, &code).join_requests.is_empty());

    // A room that is not taking requests turns strangers away without asking either.
    let d = node(dirs[3].path(), &lookup, "Dave").await;
    a.set_accepting(&code, false).unwrap();
    d.join_room(&code).await.unwrap();
    eventually("Dave to be turned away", || async {
        room(&d, &code).status == "denied"
    })
    .await;
    assert!(room(&a, &code).join_requests.is_empty());
    a.set_accepting(&code, true).unwrap();

    // A new invite code: the old one stops working, the new one gets a request through.
    let fresh = a.reset_invite(&code).unwrap().invite;
    assert_eq!(fresh.len(), 80);
    assert!(fresh.starts_with(&code));
    d.join_room(&code).await.unwrap();
    eventually("the old code to be refused", || async {
        room(&d, &code).status == "denied"
    })
    .await;
    assert!(d.join_room("not a code").await.is_err());
    d.join_room(&fresh).await.unwrap();
    let dave = d.id().to_string();
    eventually("the new code to get a request through", || async {
        room(&a, &code).join_requests.iter().any(|r| r.id == dave)
    })
    .await;
    a.approve_join(&code, &dave).await.unwrap();
    eventually("Dave to be let in", || async {
        room(&d, &code).status == "joined"
    })
    .await;
    assert_eq!(room(&d, &code).invite, fresh);

    // The settings, and the code, are still there after a restart.
    a.shutdown().await;
    drop(a);
    let a = node(dirs[0].path(), &lookup, "Alice").await;
    assert_eq!(room(&a, &code).invite, fresh);
    assert_eq!(room(&a, &code).declined, 1);
    b.shutdown().await;
    drop(b);
    let b = node(dirs[1].path(), &lookup, "Bob").await;
    assert!(b.settings().ignored.is_empty());

    for n in [a, b, c, d] {
        n.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn big_images_wait_to_be_asked_for() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = node(da.path(), &lookup, "Alice").await;
    let b = node(db.path(), &lookup, "Bob").await;
    let code = a.create_room("Pictures").await.unwrap().id;
    let general = channel(&a, &code, ChannelKind::Text);
    join(&a, &b, &code).await;

    // Something that would unpack into far more memory than its size is refused outright.
    let bomb = png_sized(60_000, 60_000, 0, 4000);
    assert!(a.send_image(&code, general, &bomb, 100, 100, "", &[]).is_err());

    b.set_settings(serde_json::json!({ "auto_image_bytes": 100_000 })).unwrap();
    assert_eq!(b.settings().auto_image_bytes, 100_000);
    let small = png(1, 50_000);
    let big = png(2, 400_000);
    let thumb = png_sized(16, 16, 0, 200);
    tokio::time::sleep(Duration::from_millis(5)).await;
    a.send_image(&code, general, &small, 640, 480, "small", &thumb).unwrap();
    eventually("the small one to arrive by itself, preview included", || async {
        last_picture(&b, &code).is_some_and(|i| {
            i.available && !i.held && i.thumb.as_deref().is_some_and(|t| t.starts_with("data:image/png;base64,"))
        })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    // A preview that is not a small image is dropped, not passed on.
    a.send_image(&code, general, &big, 640, 480, "big", &png_sized(4000, 4000, 0, 200)).unwrap();
    eventually("the big one to be announced", || async {
        texts(&b, &code).last().is_some_and(|t| t == "text:big")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let held = last_picture(&b, &code).unwrap();
    assert!(held.held && !held.available && held.thumb.is_none());
    assert!(b.image(&code, &held.hash).await.is_err());
    // Until Bob asks for it.
    b.fetch_image(&code, &held.hash).unwrap();
    eventually("the big one to arrive once asked for", || async {
        last_picture(&b, &code).is_some_and(|i| i.available && !i.held)
    })
    .await;
    assert!(b.image(&code, &held.hash).await.unwrap().1 == big);

    for n in [a, b] {
        n.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_big_room_is_not_a_full_mesh() {
    // Data saver wants three connections a room and takes five at most, so seven devices
    // are already more than connect to each other.
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..7).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut nodes = Vec::new();
    for (i, dir) in dirs.iter().enumerate() {
        nodes.push(node_with(dir.path(), &lookup, &format!("P{i}"), true).await);
    }
    let code = nodes[0].create_room("Crowd").await.unwrap().id;
    let general = channel(&nodes[0], &code, ChannelKind::Text);
    nodes[0].set_focus(Some(&code));
    for n in &nodes[1..] {
        join(&nodes[0], n, &code).await;
        n.set_focus(Some(&code));
    }
    eventually("everyone to know everyone", || async {
        nodes.iter().all(|n| room(n, &code).members.len() == 7)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    for n in &nodes {
        let online = room(n, &code).members.iter().filter(|m| m.online).count();
        assert!((2..=6).contains(&online), "{online} online, self included");
    }

    // A message still reaches everyone, through others where need be.
    nodes[6].send_message(&code, general, "hello crowd").unwrap();
    eventually("the message to reach all seven", || async {
        nodes
            .iter()
            .all(|n| texts(n, &code).last().is_some_and(|t| t == "text:hello crowd"))
    })
    .await;

    // So does word of who is in a voice channel, and those in it find each other.
    let voice = channel(&nodes[0], &code, ChannelKind::Voice);
    let mut heard = nodes[5].take_voice_receiver().unwrap();
    nodes[1].voice_join(&code, voice).unwrap();
    eventually("everyone to see who is in voice", || async {
        nodes.iter().all(|n| room(n, &code).voice.len() == 1)
    })
    .await;
    nodes[5].voice_join(&code, voice).unwrap();
    let speaker = nodes[1].id();
    let mut got = false;
    for _ in 0..600 {
        nodes[1].voice_send(b"opus-frame");
        tokio::time::sleep(Duration::from_millis(20)).await;
        if let Ok(p) = heard.try_recv() {
            assert_eq!(p.peer, speaker);
            got = true;
            break;
        }
    }
    assert!(got, "the two in voice never connected");
    nodes[1].voice_leave();
    nodes[5].voice_leave();
    eventually("everyone to see voice empty again", || async {
        nodes.iter().all(|n| room(n, &code).voice.is_empty())
    })
    .await;

    for n in nodes {
        n.shutdown().await;
    }
}

/// The owner's other devices can do what the owner does: through the device the chatroom was
/// made on while it is there, and with a copy of its key while it is not.
#[tokio::test(flavor = "multi_thread")]
async fn owner_from_any_device() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..8).map(|_| tempfile::tempdir().unwrap()).collect();
    let frank = node(dirs[6].path(), &lookup, "Frank").await;
    let gail = node(dirs[7].path(), &lookup, "Gail").await;
    let pc = node(dirs[0].path(), &lookup, "Alice").await;
    let bob = node(dirs[1].path(), &lookup, "Bob").await;
    let carol = node(dirs[2].path(), &lookup, "Carol").await;
    let dave = node(dirs[3].path(), &lookup, "Dave").await;
    let erin = node(dirs[4].path(), &lookup, "Erin").await;
    let code = pc.create_room("Friends").await.unwrap().id;
    join(&pc, &bob, &code).await;

    let phone = Node::spawn(Config {
        data_dir: dirs[5].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver: false,
        password: None,
    })
    .await
    .unwrap();
    phone.link_join(&pc.link_start().unwrap()).await.unwrap();
    eventually("the phone to be in the room", || async {
        phone.state().rooms.iter().any(|r| r.id == code && r.status == "joined")
    })
    .await;
    let r = room(&phone, &code);
    assert!(r.mine && !r.is_owner);
    // Someone else's device is still not the owner.
    assert!(bob.create_channel(&code, ChannelKind::Text, "nope").await.is_err());

    // With the PC there, the phone asks and the PC signs.
    eventually("the phone to add a channel", || async {
        phone.create_channel(&code, ChannelKind::Text, "from-phone").await.is_ok()
    })
    .await;
    eventually("Bob to see the phone's channel", || async {
        room(&bob, &code).channels.iter().any(|c| c.name == "from-phone")
    })
    .await;

    // Requests arrive at the PC and show on the phone, which can answer them.
    let (carol_id, dave_id, erin_id) = (
        carol.id().to_string(),
        dave.id().to_string(),
        erin.id().to_string(),
    );
    carol.join_room(&code).await.unwrap();
    dave.join_room(&code).await.unwrap();
    erin.join_room(&code).await.unwrap();
    eventually("the requests to show on the phone", || async {
        room(&phone, &code).join_requests.len() == 3
    })
    .await;
    phone.approve_join(&code, &carol_id).await.unwrap();
    phone.deny_join(&code, &dave_id).await.unwrap();
    eventually("Carol to be in and Dave turned away", || async {
        room(&carol, &code).status == "joined"
            && room(&dave, &code).status == "denied"
            && room(&pc, &code).join_requests.len() == 1
            && room(&phone, &code).join_requests.len() == 1
    })
    .await;

    // The phone learns the invite code when the PC replaces it.
    let invite = pc.reset_invite(&code).unwrap().invite;
    eventually("the new code to reach the phone", || async {
        room(&phone, &code).invite == invite
    })
    .await;

    // With the PC gone, the phone signs with its copy of the key.
    pc.shutdown().await;
    drop(pc);
    eventually("the phone to add a channel on its own", || async {
        phone.create_channel(&code, ChannelKind::Voice, "pc-off").await.is_ok()
    })
    .await;
    phone.remove_member(&code, &bob.id().to_string(), false).await.unwrap();
    eventually("Bob to be removed by the phone", || async {
        room(&bob, &code).status == "removed"
            && room(&carol, &code).channels.iter().any(|c| c.name == "pc-off")
    })
    .await;
    // It also takes the join requests now, and holds people to the current code.
    let frank_id = frank.id().to_string();
    // Once it has seen the PC stay away for a moment. Asking sooner works too, but the first
    // try then goes to where the PC was and takes a while to give up.
    tokio::time::sleep(Duration::from_secs(3)).await;
    frank.join_room(&code).await.unwrap();
    eventually("the old code to be refused by the phone", || async {
        room(&frank, &code).status == "denied"
    })
    .await;
    frank.join_room(&invite).await.unwrap();
    eventually("Frank's request to reach the phone", || async {
        room(&phone, &code).join_requests.iter().any(|r| r.id == frank_id)
    })
    .await;
    phone.approve_join(&code, &frank_id).await.unwrap();
    // Erin asked the PC. She gets her answer from the phone.
    phone.deny_join(&code, &erin_id).await.unwrap();
    eventually("Frank to be in and Erin turned away, with the PC off", || async {
        room(&frank, &code).status == "joined"
            && room(&erin, &code).status == "denied"
            && room(&phone, &code).join_requests.is_empty()
    })
    .await;

    // The PC takes over again, knowing what the phone decided.
    let pc = node(dirs[0].path(), &lookup, "unused").await;
    eventually("the PC to catch up", || async {
        let r = room(&pc, &code);
        r.channels.iter().any(|c| c.name == "pc-off")
            && r.join_requests.is_empty()
            && r.declined == 2
            && r.members.iter().filter(|m| m.active).count() == 3
    })
    .await;
    erin.join_room(&invite).await.unwrap();
    eventually("Erin to be turned away by the PC too", || async {
        room(&erin, &code).status == "denied"
    })
    .await;
    assert!(room(&pc, &code).join_requests.is_empty());
    eventually("people to reach the PC again", || async {
        gail.join_room(&invite).await.is_ok()
            && room(&pc, &code).join_requests.iter().any(|r| r.id == gail.id().to_string())
    })
    .await;
    pc.approve_join(&code, &gail.id().to_string()).await.unwrap();
    eventually("Gail to be in", || async { room(&gail, &code).status == "joined" }).await;
    // One log still: what the PC signs next follows what the phone signed.
    pc.create_channel(&code, ChannelKind::Text, "back").await.unwrap();
    eventually("everyone to have the same channels", || async {
        let names = |n: &Node| -> Vec<String> {
            room(n, &code).channels.iter().map(|c| c.name.clone()).collect()
        };
        let want = names(&pc);
        want.len() == 5 && names(&phone) == want && names(&carol) == want && names(&gail) == want
    })
    .await;
    assert_eq!(room(&pc, &code).members.iter().filter(|m| m.active).count(), 4);
}

/// Two of the owner's devices each sign the next room event while out of touch. Members
/// then hold different events under one number; what both said is said again for everyone.
#[tokio::test(flavor = "multi_thread")]
async fn a_split_room_log_is_repaired() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let pc = node(dirs[0].path(), &lookup, "Alice").await;
    let bob = node(dirs[1].path(), &lookup, "Bob").await;
    let code = pc.create_room("Friends").await.unwrap().id;
    join(&pc, &bob, &code).await;
    let phone = Node::spawn(Config {
        data_dir: dirs[2].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver: false,
        password: None,
    })
    .await
    .unwrap();
    phone.link_join(&pc.link_start().unwrap()).await.unwrap();
    eventually("the phone to be in the room", || async {
        phone.state().rooms.iter().any(|r| r.id == code && r.status == "joined")
    })
    .await;
    let names = |n: &Node| -> Vec<String> {
        let mut names: Vec<String> =
            room(n, &code).channels.iter().map(|c| c.name.clone()).collect();
        names.sort();
        names
    };

    // The phone signs one while the PC is off, and Bob hears of it.
    pc.shutdown().await;
    drop(pc);
    eventually("the phone to add a channel on its own", || async {
        phone.create_channel(&code, ChannelKind::Text, "from-phone").await.is_ok()
    })
    .await;
    eventually("Bob to see the phone's channel", || async {
        names(&bob).contains(&"from-phone".to_string())
    })
    .await;
    phone.shutdown().await;
    bob.shutdown().await;
    drop((phone, bob));

    // The PC, knowing nothing of that, signs another under the same number.
    let pc = node(dirs[0].path(), &lookup, "unused").await;
    pc.create_channel(&code, ChannelKind::Text, "from-pc").await.unwrap();
    assert!(!names(&pc).contains(&"from-phone".to_string()));

    let phone = node(dirs[2].path(), &lookup, "unused").await;
    let bob = node(dirs[1].path(), &lookup, "unused").await;
    eventually("everyone to have both channels", || async {
        let want = names(&pc);
        want.len() == 4
            && want.contains(&"from-phone".to_string())
            && want.contains(&"from-pc".to_string())
            && names(&phone) == want
            && names(&bob) == want
    })
    .await;
    // And the room carries on as one: the next event reaches everyone.
    eventually("the phone to add another channel", || async {
        phone.create_channel(&code, ChannelKind::Voice, "after").await.is_ok()
    })
    .await;
    eventually("everyone to have it", || async {
        let want = names(&pc);
        want.len() == 5 && names(&phone) == want && names(&bob) == want
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_is_asked_for_at_start() {
    let lookup = MemoryLookup::new();
    let dir = tempfile::tempdir().unwrap();
    let start = |password: Option<&str>| {
        Node::spawn(Config {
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
    a.set_password(None, Some("hunter2")).unwrap();
    assert!(a.has_password());
    // Changing it takes the current one.
    assert!(a.set_password(Some("nope"), Some("other")).is_err());
    a.shutdown().await;
    drop(a);

    assert!(tincan_core::locked(dir.path()).unwrap());
    assert!(start(None).await.is_err());
    assert!(start(Some("nope")).await.is_err());
    let a = start(Some("hunter2")).await.unwrap();
    // The same device, still holding its chatroom's key.
    assert_eq!(a.id(), id);
    assert!(room(&a, &code).is_owner);
    a.create_channel(&code, ChannelKind::Text, "still-mine").await.unwrap();
    a.set_password(Some("hunter2"), None).unwrap();
    a.shutdown().await;
    drop(a);
    assert!(!tincan_core::locked(dir.path()).unwrap());
    let a = start(None).await.unwrap();
    assert_eq!(a.id(), id);
}

#[tokio::test(flavor = "multi_thread")]
async fn showing_a_screen() {
    use tincan_core::VideoFrame;
    let lookup = MemoryLookup::new();
    let (da, db, dc) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = node(da.path(), &lookup, "Alice").await;
    let b = node(db.path(), &lookup, "Bob").await;
    let c = node(dc.path(), &lookup, "Carol").await;
    let code = a.create_room("Friends").await.unwrap().id;
    join(&a, &b, &code).await;
    join(&a, &c, &code).await;
    let voice = channel(&a, &code, ChannelKind::Voice);
    let alice = a.id().to_string();
    let frame = |key: bool, ts: u64, data: &'static [u8]| VideoFrame {
        key,
        ts,
        data: data.into(),
    };

    // Only from a voice channel, and everyone sees that there is something to watch.
    assert!(a.stream_start("A game").is_err());
    a.voice_join(&code, voice).unwrap();
    b.voice_join(&code, voice).unwrap();
    a.stream_start("A game").unwrap();
    for n in [&b, &c] {
        eventually("the stream to show", || async {
            room(n, &code)
                .voice
                .iter()
                .any(|v| v.id == alice && v.stream.as_deref() == Some("A game"))
        })
        .await;
    }
    let mut demand = a.stream_demand();
    assert_eq!(demand.borrow_and_update().viewers, 0);

    // It is for those in the channel.
    assert!(c.stream_watch(&code, &alice).await.is_err());
    assert_eq!(a.stream_demand().borrow().viewers, 0);

    // Bob watches. Alice hears of it and is asked for a frame that stands on its own; what
    // comes before one is of no use to him and is not sent.
    let mut watching = b.stream_watch(&code, &alice).await.unwrap();
    eventually("Alice to have a viewer", || async {
        a.state().voice.is_some_and(|v| v.viewers == [b.person().to_string()])
    })
    .await;
    let asked = *demand.borrow_and_update();
    assert_eq!(asked.viewers, 1);
    assert!(asked.key > 0);
    a.stream_send(frame(false, 1, b"delta-0"));
    a.stream_send(frame(true, 2, b"key-1"));
    a.stream_send(frame(false, 3, b"delta-1"));
    for (key, ts, data) in [(true, 2, &b"key-1"[..]), (false, 3, b"delta-1")] {
        let got = tokio::time::timeout(Duration::from_secs(10), watching.recv())
            .await
            .expect("a frame in time")
            .expect("still watching");
        assert_eq!((got.key, got.ts, &got.data[..]), (key, ts, data));
    }

    // Bob stops taking frames: Alice lets go of what is waiting for him and is asked for
    // another key frame, and that is where he picks up again.
    static BIG: [u8; 256 * 1024] = [7; 256 * 1024];
    let before = demand.borrow_and_update().key;
    let mut ts = 10;
    for _ in 0..2000 {
        ts += 1;
        a.stream_send(frame(false, ts, &BIG));
        if demand.borrow().key > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(demand.borrow_and_update().key > before, "never fell behind");
    a.stream_send(frame(false, 5000, b"delta-lost"));
    a.stream_send(frame(true, 5001, b"key-2"));
    let mut last = 0;
    loop {
        let got = tokio::time::timeout(Duration::from_secs(20), watching.recv())
            .await
            .expect("a frame in time")
            .expect("still watching");
        assert!(got.ts > last, "frames out of order");
        last = got.ts;
        assert_ne!(got.ts, 5000, "a frame nothing could be made of");
        if got.ts == 5001 {
            assert!(got.key);
            break;
        }
    }

    // No longer watching.
    drop(watching);
    eventually("Alice to have no viewers", || async {
        a.stream_demand().borrow().viewers == 0
            && a.state().voice.is_some_and(|v| v.viewers.is_empty())
    })
    .await;

    // Alice stops: it ends for whoever is watching, and nobody is shown a stream.
    let mut watching = b.stream_watch(&code, &alice).await.unwrap();
    a.stream_stop();
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        while watching.recv().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "the stream never ended for Bob");
    eventually("the stream to be gone", || async {
        room(&b, &code).voice.iter().all(|v| v.stream.is_none())
    })
    .await;
    assert!(b.stream_watch(&code, &alice).await.is_err());

    // Leaving the channel ends it too.
    a.stream_start("Again").unwrap();
    assert!(a.state().voice.unwrap().stream.is_some());
    a.voice_leave();
    a.voice_join(&code, voice).unwrap();
    assert!(a.state().voice.unwrap().stream.is_none());
}
