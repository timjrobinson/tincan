//! Shared by the end-to-end tests: several clients in one process, talking over loopback.
//!
//! `Client` is a `Node` driven the way the interface drives it: IDs as the hex strings
//! that views carry, so a test reads like what a person did.

#![allow(dead_code)]

use std::{future::Future, ops::Deref, path::Path, time::Duration};

use tincan_core::{
    parse_device, parse_hash, parse_person, parse_room, ChannelKind, Config, ImageView,
    MemoryLookup, MessageView, NetMode, Node, Picture, RoomView, VideoFrame,
};
use tokio::sync::mpsc;

pub struct Client(pub Node);

impl Deref for Client {
    type Target = Node;
    fn deref(&self) -> &Node {
        &self.0
    }
}

type Result<T> = anyhow::Result<T>;

impl Client {
    pub async fn spawn(config: Config) -> Result<Client> {
        Ok(Client(Node::spawn(config).await?))
    }

    pub fn send_message(&self, room: &str, channel: u32, text: &str) -> Result<()> {
        self.0.send_message(&parse_room(room)?, channel, text)
    }

    /// Posts and waits until the room takes it: a device that has only just joined may
    /// not write until a member has told it what it holds.
    pub async fn say(&self, room: &str, channel: u32, text: &str) {
        eventually("to be allowed to post", || async {
            match self.send_message(room, channel, text) {
                Ok(()) => true,
                Err(err) if err.to_string().contains("still syncing") => false,
                Err(err) => panic!("could not post: {err:#}"),
            }
        })
        .await;
    }

    pub fn messages(
        &self,
        room: &str,
        channel: u32,
        before: Option<(u64, String)>,
        limit: usize,
    ) -> Result<Vec<MessageView>> {
        self.0.messages(&parse_room(room)?, channel, before, limit)
    }

    pub async fn leave_room(&self, room: &str) -> Result<()> {
        self.0.leave_room(&parse_room(room)?).await
    }

    pub async fn approve_join(&self, room: &str, requester: &str) -> Result<()> {
        self.0
            .approve_join(&parse_room(room)?, &parse_device(requester)?)
            .await
    }

    pub async fn deny_join(&self, room: &str, requester: &str) -> Result<()> {
        self.0
            .deny_join(&parse_room(room)?, &parse_device(requester)?)
            .await
    }

    pub async fn remove_member(&self, room: &str, member: &str, purge: bool) -> Result<()> {
        self.0
            .remove_member(&parse_room(room)?, &parse_person(member)?, purge)
            .await
    }

    pub async fn create_channel(&self, room: &str, kind: ChannelKind, name: &str) -> Result<()> {
        self.0.create_channel(&parse_room(room)?, kind, name).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_image(
        &self,
        room: &str,
        channel: u32,
        data: &[u8],
        width: u32,
        height: u32,
        text: &str,
        thumb: &[u8],
    ) -> Result<()> {
        let picture = Picture {
            data: data.to_vec(),
            width,
            height,
            text: text.to_string(),
            thumb: thumb.to_vec(),
        };
        self.0
            .send_image(&parse_room(room)?, channel, picture)
            .await
    }

    pub async fn image(&self, room: &str, hash: &str) -> Result<(&'static str, Vec<u8>)> {
        self.0.image(&parse_room(room)?, &parse_hash(hash)?).await
    }

    pub fn fetch_image(&self, room: &str, hash: &str) -> Result<()> {
        self.0.fetch_image(&parse_room(room)?, &parse_hash(hash)?)
    }

    pub fn voice_join(&self, room: &str, channel: u32) -> Result<()> {
        self.0.voice_join(&parse_room(room)?, channel)
    }

    pub fn set_focus(&self, room: Option<&str>) {
        self.0
            .set_focus(room.and_then(|room| parse_room(room).ok()))
    }

    pub fn reset_invite(&self, room: &str) -> Result<RoomView> {
        self.0.reset_invite(&parse_room(room)?)
    }

    pub fn set_accepting(&self, room: &str, accepting: bool) -> Result<()> {
        self.0.set_accepting(&parse_room(room)?, accepting)
    }

    pub fn forget_declined(&self, room: &str) -> Result<()> {
        self.0.forget_declined(&parse_room(room)?)
    }

    /// The code to give a new device.
    pub fn link_start(&self) -> Result<String> {
        Ok(self.0.link_start()?.code)
    }

    pub async fn stream_watch(
        &self,
        room: &str,
        device: &str,
    ) -> Result<mpsc::Receiver<VideoFrame>> {
        self.0
            .stream_watch(&parse_room(room)?, &parse_device(device)?)
            .await
    }
}

pub async fn node(dir: &Path, lookup: &MemoryLookup, name: &str) -> Client {
    node_with(dir, lookup, name, false).await
}

pub async fn node_with(dir: &Path, lookup: &MemoryLookup, name: &str, data_saver: bool) -> Client {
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
    Client(node)
}

/// Waits for `cond` to hold, for twenty seconds at most.
pub async fn eventually<F, Fut>(what: &str, mut cond: F)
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

pub fn room(node: &Node, id: &str) -> RoomView {
    node.state()
        .rooms
        .into_iter()
        .find(|r| r.id == id)
        .expect("room")
}

pub fn channel(node: &Node, id: &str, kind: ChannelKind) -> u32 {
    room(node, id)
        .channels
        .iter()
        .find(|c| c.kind == kind)
        .expect("channel")
        .id
}

/// Everything in the room's first text channel, as `kind:text`.
pub fn texts(node: &Client, id: &str) -> Vec<String> {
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

/// Asks to join and has the owner approve. Returns once the joiner is in, has the room's
/// channels and may write.
pub async fn join(owner: &Client, joiner: &Client, code: &str) {
    let pending = joiner.join_room(code).await.unwrap();
    assert_eq!(pending.status, "pending");
    let me = joiner.id().to_string();
    let room_id = &code[..64];
    eventually("join request to reach the owner", || async {
        room(owner, room_id)
            .join_requests
            .iter()
            .any(|r| r.id == me)
    })
    .await;
    owner.approve_join(room_id, &me).await.unwrap();
    settled(joiner, room_id).await;
}

/// Waits until a device that was let into a room is a member in every sense.
pub async fn settled(joiner: &Client, room_id: &str) {
    let me = joiner.person().to_string();
    eventually("joiner to be admitted and synced", || async {
        let Some(r) = joiner.state().rooms.into_iter().find(|r| r.id == room_id) else {
            return false;
        };
        r.status == "joined"
            && r.members.iter().any(|m| m.id == me && m.active)
            && !r.channels.is_empty()
            && r.members.iter().any(|m| m.id != me && m.online)
            // And has heard from a member what it holds, which is what lets it write.
            && joiner.can_post(&tincan_core::parse_room(room_id).unwrap())
    })
    .await;
}

pub fn png_sized(width: u32, height: u32, fill: u8, len: usize) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.resize(len.max(data.len()), fill);
    data
}

pub fn png(fill: u8, len: usize) -> Vec<u8> {
    png_sized(640, 480, fill, len)
}

/// The newest message in the room's text channel, if it carries an image: its hash and
/// whether the bytes are here.
pub fn last_image(node: &Client, id: &str) -> Option<(String, bool)> {
    last_picture(node, id).map(|i| (i.hash, i.available))
}

/// The newest message's image, in full.
pub fn last_picture(node: &Client, id: &str) -> Option<ImageView> {
    let ch = channel(node, id, ChannelKind::Text);
    node.messages(id, ch, None, 1).unwrap().pop()?.image
}
