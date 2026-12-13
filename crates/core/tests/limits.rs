//! Keeping a room usable: posting limits, ignoring, deleting, declining, big rooms.

mod common;

use std::time::Duration;

#[allow(unused_imports)]
use common::*;
#[allow(unused_imports)]
use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node};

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
        texts(&a, &code)
            .iter()
            .filter(|t| t.starts_with("text:spam"))
            .count()
            == sent
    })
    .await;

    // Bob ignores Mallory: nothing more of hers is taken in, by text or by picture. Alice
    // still gets it.
    let before = texts(&b, &code).len();
    let mallory = c.id().to_string();
    b.set_settings(serde_json::json!({ "ignored": [mallory] }))
        .unwrap();
    assert!(b
        .set_settings(serde_json::json!({ "nonsense": 1 }))
        .is_err());
    tokio::time::sleep(Duration::from_millis(2100)).await;
    c.send_message(&code, general, "can you hear me").unwrap();
    c.send_image(&code, general, &png(3, 20_000), 640, 480, "", &[])
        .await
        .unwrap();
    eventually("Alice to get both", || async {
        last_image(&a, &code).is_some_and(|(_, here)| here)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(texts(&b, &code).len(), before);
    assert_eq!(
        std::fs::read_dir(dirs[1].path().join("images"))
            .unwrap()
            .count(),
        0
    );
    // Changing his mind brings it all in.
    b.set_settings(serde_json::json!({ "ignored": [] }))
        .unwrap();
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
                && !all
                    .iter()
                    .any(|t| t.contains("spam") || t.contains("hear me"))
        })
    })
    .await;
    eventually("her picture to be deleted too", || async {
        [0, 1].iter().all(|i| {
            std::fs::read_dir(dirs[*i].path().join("images"))
                .unwrap()
                .count()
                == 0
        })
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
        texts(&a, &code)
            .last()
            .is_some_and(|t| t == "text:quiet again")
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
    nodes[6]
        .send_message(&code, general, "hello crowd")
        .unwrap();
    eventually("the message to reach all seven", || async {
        nodes.iter().all(|n| {
            texts(n, &code)
                .last()
                .is_some_and(|t| t == "text:hello crowd")
        })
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
