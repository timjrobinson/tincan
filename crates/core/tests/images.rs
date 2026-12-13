//! Pictures: arriving, being held back, previews.

mod common;

use std::time::Duration;

#[allow(unused_imports)]
use common::*;
#[allow(unused_imports)]
use tincan_core::{ChannelKind, Config, MemoryLookup, NetMode, Node};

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
    assert!(a
        .send_image(&code, general, b"not a picture", 1, 1, "", &[])
        .await
        .is_err());
    tokio::time::sleep(Duration::from_millis(5)).await;
    a.send_image(&code, general, &picture, 640, 480, "look", &[])
        .await
        .unwrap();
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
    b.send_image(&code, general, &second, 10, 10, "", &[])
        .await
        .unwrap();
    eventually("both images to reach Carol", || async {
        last_image(&c, &code).is_some_and(|(_, here)| here) && c.image(&code, &hash).await.is_ok()
    })
    .await;
    assert!(
        c.image(&code, &last_image(&c, &code).unwrap().0)
            .await
            .unwrap()
            .1
            == second
    );

    // Leaving takes the files with it.
    c.leave_room(&code).await.unwrap();
    assert_eq!(
        std::fs::read_dir(dc.path().join("images")).unwrap().count(),
        0
    );
    for n in [b, c] {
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
    assert!(a
        .send_image(&code, general, &bomb, 100, 100, "", &[])
        .await
        .is_err());

    b.set_settings(serde_json::json!({ "auto_image_bytes": 100_000 }))
        .unwrap();
    assert_eq!(b.settings().auto_image_bytes, 100_000);
    let small = png(1, 50_000);
    let big = png(2, 400_000);
    let thumb = png_sized(16, 16, 0, 200);
    tokio::time::sleep(Duration::from_millis(5)).await;
    a.send_image(&code, general, &small, 640, 480, "small", &thumb)
        .await
        .unwrap();
    eventually(
        "the small one to arrive by itself, preview included",
        || async {
            last_picture(&b, &code).is_some_and(|i| {
                i.available
                    && !i.held
                    && i.thumb
                        .as_deref()
                        .is_some_and(|t| t.starts_with("data:image/png;base64,"))
            })
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    // A preview that is not a small image is dropped, not passed on.
    a.send_image(
        &code,
        general,
        &big,
        640,
        480,
        "big",
        &png_sized(4000, 4000, 0, 200),
    )
    .await
    .unwrap();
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
