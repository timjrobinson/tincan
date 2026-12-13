//! Showing a screen: who may watch, key frames, falling behind, stopping.

mod common;

use std::time::Duration;

#[allow(unused_imports)]
use common::*;
#[allow(unused_imports)]
use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node};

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
    let live = a.stream_start("A game").unwrap();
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
        a.state()
            .voice
            .is_some_and(|v| v.viewers == [b.person().to_string()])
    })
    .await;
    let asked = *demand.borrow_and_update();
    assert_eq!(asked.viewers, 1);
    assert!(asked.key > 0);
    a.stream_send(live, frame(false, 1, b"delta-0"));
    a.stream_send(live, frame(true, 2, b"key-1"));
    a.stream_send(live, frame(false, 3, b"delta-1"));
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
        a.stream_send(live, frame(false, ts, &BIG));
        if demand.borrow().key > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(demand.borrow_and_update().key > before, "never fell behind");
    a.stream_send(live, frame(false, 5000, b"delta-lost"));
    a.stream_send(live, frame(true, 5001, b"key-2"));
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
    a.stream_stop(None);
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
    let again = a.stream_start("Again").unwrap();
    assert_ne!(again, live);
    assert!(a.state().voice.unwrap().stream.is_some());
    a.voice_leave();
    a.voice_join(&code, voice).unwrap();
    assert!(a.state().voice.unwrap().stream.is_none());
}
