//! One person with several devices, and an owner acting from any of them.

mod common;

use std::time::Duration;

#[allow(unused_imports)]
use common::*;
#[allow(unused_imports)]
use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node, PersonId};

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
    let phone = Client::spawn(Config {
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
    assert_eq!(phone.person(), PersonId::of_first_device(pc.id()));
    assert_ne!(phone.id(), pc.id());
    assert_eq!(phone.state().me.name.as_deref(), Some("Alice"));
    assert_eq!(pc.state().me.devices, 2);
    eventually("the phone to be let into the room", || async {
        phone
            .state()
            .rooms
            .iter()
            .any(|r| r.id == code && r.status == "joined")
            && texts(&phone, &code)
                .last()
                .is_some_and(|t| t == "text:from the pc")
    })
    .await;
    assert!(room(&phone, &code).mine && !room(&phone, &code).is_owner);

    // What it writes is Alice's, and she is still one member.
    eventually("the phone to be able to post", || async {
        phone.send_message(&code, general, "from the phone").is_ok()
    })
    .await;
    eventually("Bob to hear the phone", || async {
        texts(&bob, &code)
            .last()
            .is_some_and(|t| t == "text:from the phone")
    })
    .await;
    let ch = channel(&bob, &code, ChannelKind::Text);
    let last = bob.messages(&code, ch, None, 1).unwrap().pop().unwrap();
    assert_eq!(last.author, pc.id().to_string());
    let r = room(&bob, &code);
    assert_eq!(r.members.len(), 2);
    assert_eq!(r.members.iter().find(|m| m.is_owner).unwrap().devices, 2);
    assert_eq!(
        texts(&bob, &code)
            .iter()
            .filter(|t| *t == "system:joined")
            .count(),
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
        phone
            .state()
            .rooms
            .iter()
            .any(|r| r.id == second && r.status == "joined")
    })
    .await;
    // Leaving a room the PC owns from the phone does not delete it: the phone comes back.
    phone.leave_room(&second).await.unwrap();
    eventually("the phone to be back in the room its PC owns", || async {
        phone
            .state()
            .rooms
            .iter()
            .any(|r| r.id == second && r.status == "joined")
    })
    .await;
    assert!(pc.state().rooms.iter().any(|r| r.id == second));

    // It works the other way round too: Bob started here, and links a second device. The
    // owner is not asked, because the room already knows Bob.
    let bob2 = Client::spawn(Config {
        data_dir: dirs[3].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver: false,
        password: None,
    })
    .await
    .unwrap();
    bob2.link_join(&bob.link_start().unwrap()).await.unwrap();
    eventually("Bob's second device to be let in", || async {
        bob2.state()
            .rooms
            .iter()
            .any(|r| r.id == code && r.status == "joined")
            && texts(&bob2, &code) == texts(&pc, &code)
    })
    .await;
    assert!(room(&pc, &code).join_requests.is_empty());
    assert_eq!(room(&pc, &code).members.len(), 2);
    // Bob leaving on one device leaves on the other.
    let third = bob.create_room("Bob's").await.unwrap().id;
    eventually("Bob's room to reach his second device", || async {
        bob2.state()
            .rooms
            .iter()
            .any(|r| r.id == third && r.status == "joined")
    })
    .await;

    // Removing a person removes every device of theirs, with one notice.
    pc.remove_member(&code, &bob.id().to_string(), false)
        .await
        .unwrap();
    eventually("both of Bob's devices to be out", || async {
        room(&bob, &code).status == "removed" && room(&bob2, &code).status == "removed"
    })
    .await;
    eventually("the phone to see one removal", || async {
        let all = texts(&phone, &code);
        all.iter().filter(|t| *t == "system:removed").count() == 1
            && room(&phone, &code)
                .members
                .iter()
                .filter(|m| m.active)
                .count()
                == 1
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
    assert_eq!(phone.person(), PersonId::of_first_device(pc.id()));
    assert_eq!(phone.state().me.name.as_deref(), Some("Alicia"));
    eventually("the phone to reconnect", || async {
        room(&phone, &code)
            .members
            .iter()
            .filter(|m| m.online)
            .count()
            == 2
    })
    .await;

    for n in [pc, bob, phone, bob2] {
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

    let phone = Client::spawn(Config {
        data_dir: dirs[5].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver: false,
        password: None,
    })
    .await
    .unwrap();
    phone.link_join(&pc.link_start().unwrap()).await.unwrap();
    eventually("the phone to be in the room", || async {
        phone
            .state()
            .rooms
            .iter()
            .any(|r| r.id == code && r.status == "joined")
    })
    .await;
    let r = room(&phone, &code);
    assert!(r.mine && !r.is_owner);
    // Someone else's device is still not the owner.
    assert!(bob
        .create_channel(&code, ChannelKind::Text, "nope")
        .await
        .is_err());

    // With the PC there, the phone asks and the PC signs.
    eventually("the phone to add a channel", || async {
        phone
            .create_channel(&code, ChannelKind::Text, "from-phone")
            .await
            .is_ok()
    })
    .await;
    eventually("Bob to see the phone's channel", || async {
        room(&bob, &code)
            .channels
            .iter()
            .any(|c| c.name == "from-phone")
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
        phone
            .create_channel(&code, ChannelKind::Voice, "pc-off")
            .await
            .is_ok()
    })
    .await;
    phone
        .remove_member(&code, &bob.id().to_string(), false)
        .await
        .unwrap();
    eventually("Bob to be removed by the phone", || async {
        room(&bob, &code).status == "removed"
            && room(&carol, &code)
                .channels
                .iter()
                .any(|c| c.name == "pc-off")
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
        room(&phone, &code)
            .join_requests
            .iter()
            .any(|r| r.id == frank_id)
    })
    .await;
    phone.approve_join(&code, &frank_id).await.unwrap();
    // Erin asked the PC. She gets her answer from the phone.
    phone.deny_join(&code, &erin_id).await.unwrap();
    eventually(
        "Frank to be in and Erin turned away, with the PC off",
        || async {
            room(&frank, &code).status == "joined"
                && room(&erin, &code).status == "denied"
                && room(&phone, &code).join_requests.is_empty()
        },
    )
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
            && room(&pc, &code)
                .join_requests
                .iter()
                .any(|r| r.id == gail.id().to_string())
    })
    .await;
    pc.approve_join(&code, &gail.id().to_string())
        .await
        .unwrap();
    eventually("Gail to be in", || async {
        room(&gail, &code).status == "joined"
    })
    .await;
    // One log still: what the PC signs next follows what the phone signed.
    pc.create_channel(&code, ChannelKind::Text, "back")
        .await
        .unwrap();
    eventually("everyone to have the same channels", || async {
        let names = |n: &Node| -> Vec<String> {
            room(n, &code)
                .channels
                .iter()
                .map(|c| c.name.clone())
                .collect()
        };
        let want = names(&pc);
        want.len() == 5 && names(&phone) == want && names(&carol) == want && names(&gail) == want
    })
    .await;
    assert_eq!(
        room(&pc, &code).members.iter().filter(|m| m.active).count(),
        4
    );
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
    let phone = Client::spawn(Config {
        data_dir: dirs[2].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver: false,
        password: None,
    })
    .await
    .unwrap();
    phone.link_join(&pc.link_start().unwrap()).await.unwrap();
    eventually("the phone to be in the room", || async {
        phone
            .state()
            .rooms
            .iter()
            .any(|r| r.id == code && r.status == "joined")
    })
    .await;
    let names = |n: &Node| -> Vec<String> {
        let mut names: Vec<String> = room(n, &code)
            .channels
            .iter()
            .map(|c| c.name.clone())
            .collect();
        names.sort();
        names
    };

    // The phone signs one while the PC is off, and Bob hears of it.
    pc.shutdown().await;
    drop(pc);
    eventually("the phone to add a channel on its own", || async {
        phone
            .create_channel(&code, ChannelKind::Text, "from-phone")
            .await
            .is_ok()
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
    pc.create_channel(&code, ChannelKind::Text, "from-pc")
        .await
        .unwrap();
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
        phone
            .create_channel(&code, ChannelKind::Voice, "after")
            .await
            .is_ok()
    })
    .await;
    eventually("everyone to have it", || async {
        let want = names(&pc);
        want.len() == 5 && names(&phone) == want && names(&bob) == want
    })
    .await;
}

/// A chatroom made on a device that was linked, not on the person's first: it is the
/// person's, whoever looks, and their first device is let into it without being asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_made_on_a_linked_device() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let pc = node(dirs[0].path(), &lookup, "Alice").await;
    let bob = node(dirs[1].path(), &lookup, "Bob").await;
    let phone = Client::spawn(Config {
        data_dir: dirs[2].path().to_path_buf(),
        net: NetMode::Local(lookup.clone()),
        data_saver: false,
        password: None,
    })
    .await
    .unwrap();
    phone.link_join(&pc.link_start().unwrap()).await.unwrap();
    assert_eq!(phone.person(), PersonId::of_first_device(pc.id()));

    let code = phone.create_room("Trip").await.unwrap().id;
    let general = channel(&phone, &code, ChannelKind::Text);
    let made = room(&phone, &code);
    assert!(made.is_owner && made.mine);
    // The member is Alice, not the phone.
    assert_eq!(made.members.len(), 1);
    assert_eq!(made.members[0].id, pc.id().to_string());
    assert!(made.members[0].is_owner);
    phone
        .send_message(&code, general, "made on the phone")
        .unwrap();

    // Her first device hears of the room from the phone and is in it, as her.
    // Longer than `eventually` gives: on Windows this once took more than its 20 seconds
    // (the pc asks at the room's address, perhaps before the phone is listening there, and
    // asks again every eight). How long it took is printed.
    let started = std::time::Instant::now();
    loop {
        let there = pc
            .state()
            .rooms
            .iter()
            .any(|r| r.id == code && r.status == "joined")
            && texts(&pc, &code)
                .last()
                .is_some_and(|t| t == "text:made on the phone");
        if there {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "timed out waiting for the pc to be in the room"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("the pc was in the room after {:?}", started.elapsed());
    let seen = room(&pc, &code);
    assert!(seen.mine && !seen.is_owner);
    assert_eq!(seen.members.len(), 1);
    eventually("both devices to be counted", || async {
        room(&phone, &code).members[0].devices == 2
    })
    .await;
    eventually("the pc to be able to post", || async {
        pc.send_message(&code, general, "from the pc").is_ok()
    })
    .await;

    // Someone else sees one person, the owner, whichever device wrote.
    join(&phone, &bob, &code).await;
    eventually("Bob to have the history", || async {
        let all = texts(&bob, &code);
        all.contains(&"text:made on the phone".to_string())
            && all.contains(&"text:from the pc".to_string())
    })
    .await;
    let r = room(&bob, &code);
    assert_eq!(r.members.len(), 2);
    let owner = r.members.iter().find(|m| m.is_owner).unwrap();
    assert_eq!(
        (owner.id.as_str(), owner.devices),
        (pc.id().to_string().as_str(), 2)
    );
    let ch = channel(&bob, &code, ChannelKind::Text);
    for m in bob.messages(&code, ch, None, 50).unwrap() {
        if m.text == "made on the phone" || m.text == "from the pc" {
            assert_eq!(m.author, pc.id().to_string(), "{}", m.text);
        }
    }
    // One arrival notice for Alice, one for Bob.
    assert_eq!(
        texts(&bob, &code)
            .iter()
            .filter(|t| *t == "system:joined")
            .count(),
        2
    );
}
