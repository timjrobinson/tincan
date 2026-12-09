//! The running client: one iroh endpoint for the user, one more for each room they own, and a
//! direct connection to every other online member of each room.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use bytes::Bytes;
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::{presets, Connection, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler, Router},
    Endpoint, EndpointAddr, PublicKey, RelayMode, SecretKey,
};
use serde::{de::DeserializeOwned, Serialize};
use tokio::{
    sync::{broadcast, mpsc, Notify},
    task::AbortHandle,
    time::timeout,
};
use tracing::{debug, warn};

use crate::{
    state::{Check, Effect, RoomState, Status},
    store::{JoinRequestRow, RoomRow, Store},
    types::*,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DIAL_TICK: Duration = Duration::from_secs(5);
const JOIN_RETRY: Duration = Duration::from_secs(8);
const MAX_JOIN_REQUESTS: usize = 20;
const EVENT_BATCH: usize = 100;

pub struct Config {
    pub data_dir: PathBuf,
    pub net: NetMode,
}

#[derive(Clone)]
pub enum NetMode {
    /// The public iroh network: n0's address lookup and relays, with hole punching.
    Default,
    /// No relays and no outside lookups: endpoints find each other through the shared table
    /// on loopback. For tests.
    Local(MemoryLookup),
}

/// An opus frame from someone in our voice channel.
#[derive(Debug, Clone)]
pub struct VoicePacket {
    pub peer: PublicKey,
    pub seq: u32,
    pub data: Bytes,
}

#[derive(Clone)]
pub struct Node(Arc<Inner>);

struct Inner {
    secret: SecretKey,
    me: PublicKey,
    net: NetMode,
    endpoint: Endpoint,
    router: OnceLock<Router>,
    store: Mutex<Store>,
    name: Mutex<Option<String>>,
    rooms: Mutex<HashMap<RoomId, Arc<Room>>>,
    ui: broadcast::Sender<UiEvent>,
    voice: Mutex<MyVoice>,
    voice_tx: mpsc::Sender<VoicePacket>,
    voice_rx: Mutex<Option<mpsc::Receiver<VoicePacket>>>,
    conn_ids: AtomicU64,
}

#[derive(Default)]
struct MyVoice {
    at: Option<(RoomId, ChannelId)>,
    muted: bool,
    seq: u32,
}

struct Room {
    id: RoomId,
    /// Present only on the owner's machine.
    secret: Option<SecretKey>,
    state: Mutex<RoomState>,
    peers: Mutex<HashMap<PublicKey, Peer>>,
    dialing: Mutex<HashSet<PublicKey>>,
    dial_backoff: Mutex<HashMap<PublicKey, (u32, Instant)>>,
    /// Open join requests still connected and waiting for the owner's decision.
    waiters: Mutex<HashMap<PublicKey, Vec<mpsc::UnboundedSender<JoinReply>>>>,
    tasks: Mutex<Vec<AbortHandle>>,
    /// The room's own endpoint, which takes join requests. Owner only.
    router: Mutex<Option<Router>>,
    poke: Notify,
    /// Serialises local writes so two of them cannot take the same sequence number.
    append: Mutex<()>,
}

struct Peer {
    conn_id: u64,
    conn: Connection,
    tx: mpsc::UnboundedSender<PeerMsg>,
    we_dialed: bool,
    voice: Option<ChannelId>,
    muted: bool,
}

enum Applied {
    New,
    Dup,
    Gap,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn write_frame<T: Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    let bytes = postcard::to_stdvec(msg)?;
    ensure!(bytes.len() <= MAX_FRAME, "frame too large");
    send.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    send.write_all(&bytes).await?;
    Ok(())
}

async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_FRAME, "frame too large");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(postcard::from_bytes(&buf)?)
}

async fn bind_endpoint(net: &NetMode, secret: SecretKey) -> Result<Endpoint> {
    match net {
        NetMode::Default => Ok(Endpoint::builder(presets::N0)
            .secret_key(secret)
            .bind()
            .await?),
        NetMode::Local(lookup) => {
            let ep = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .address_lookup(lookup.clone())
                .secret_key(secret)
                .bind()
                .await?;
            let mut addr = EndpointAddr::new(ep.id());
            for sock in ep.bound_sockets() {
                if sock.is_ipv4() {
                    addr = addr.with_ip_addr(([127, 0, 0, 1], sock.port()).into());
                }
            }
            lookup.add_endpoint_info(addr);
            Ok(ep)
        }
    }
}

impl Node {
    pub async fn spawn(config: Config) -> Result<Node> {
        std::fs::create_dir_all(&config.data_dir)?;
        let store = Store::open(&config.data_dir.join("tincan.db"))?;
        let secret = match store.kv_get("secret")? {
            Some(bytes) => {
                let arr: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| anyhow!("stored identity key is corrupt"))?;
                SecretKey::from_bytes(&arr)
            }
            None => {
                let key = SecretKey::generate();
                store.kv_set("secret", &key.to_bytes())?;
                key
            }
        };
        let name = store
            .kv_get("name")?
            .and_then(|b| String::from_utf8(b).ok());
        let rows = store.rooms()?;

        let endpoint = bind_endpoint(&config.net, secret.clone()).await?;
        let (ui, _) = broadcast::channel(1024);
        let (voice_tx, voice_rx) = mpsc::channel(256);
        let inner = Arc::new(Inner {
            me: secret.public(),
            secret,
            net: config.net,
            endpoint: endpoint.clone(),
            router: OnceLock::new(),
            store: Mutex::new(store),
            name: Mutex::new(name),
            rooms: Mutex::new(HashMap::new()),
            ui,
            voice: Mutex::new(MyVoice::default()),
            voice_tx,
            voice_rx: Mutex::new(Some(voice_rx)),
            conn_ids: AtomicU64::new(1),
        });
        let router = Router::builder(endpoint)
            .accept(ALPN_PEER, PeerProto(Arc::downgrade(&inner)))
            .spawn();
        let _ = inner.router.set(router);

        for row in rows {
            let id = row.id;
            if let Err(err) = inner.load_room(row).await {
                warn!(room = %id.fmt_short(), "failed to load room: {err:#}");
            }
        }
        Ok(Node(inner))
    }

    pub async fn shutdown(&self) {
        let rooms: Vec<_> = lock(&self.0.rooms).drain().map(|(_, r)| r).collect();
        for room in rooms {
            self.0.teardown(&room).await;
        }
        if let Some(router) = self.0.router.get() {
            let _ = router.shutdown().await;
        }
    }

    pub fn id(&self) -> PublicKey {
        self.0.me
    }

    pub fn subscribe(&self) -> broadcast::Receiver<UiEvent> {
        self.0.ui.subscribe()
    }

    /// Received voice frames. Can be taken once.
    pub fn take_voice_receiver(&self) -> Option<mpsc::Receiver<VoicePacket>> {
        lock(&self.0.voice_rx).take()
    }

    pub fn state(&self) -> StateView {
        let rooms: Vec<_> = lock(&self.0.rooms).values().cloned().collect();
        let mut views: Vec<_> = rooms.iter().map(|r| self.0.room_view(r)).collect();
        views.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        StateView {
            me: self.0.profile(),
            rooms: views,
            voice: self.0.my_voice_view(),
        }
    }

    pub fn set_name(&self, name: &str) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        lock(&self.0.store).kv_set("name", name.as_bytes())?;
        *lock(&self.0.name) = Some(name.clone());
        let _ = self.0.ui.send(UiEvent::Profile {
            me: self.0.profile(),
        });
        let rooms: Vec<_> = lock(&self.0.rooms).values().cloned().collect();
        for room in rooms {
            let stale = {
                let st = lock(&room.state);
                st.status == Status::Joined
                    && st
                        .member(&self.0.me)
                        .is_some_and(|m| m.active && m.name != name)
            };
            if stale {
                let body = EventBody::Profile { name: name.clone() };
                if let Err(err) = self.0.append_own(&room, body) {
                    debug!("could not publish new name: {err:#}");
                }
            }
        }
        Ok(())
    }

    pub async fn create_room(&self, name: &str) -> Result<RoomView> {
        let inner = &self.0;
        let name = name.trim().to_string();
        check_name(&name)?;
        let my_name = inner.require_name()?;
        let secret = SecretKey::generate();
        let id = secret.public();
        let row = RoomRow {
            id,
            secret: Some(secret.to_bytes()),
            name: name.clone(),
            status: Status::Joined.as_str().into(),
            owner: Some(inner.me),
            my_admit: None,
        };
        lock(&inner.store).put_room(&row, now_ms())?;
        let room = inner.load_room(row).await?;
        for body in [
            EventBody::RoomMeta {
                name,
                owner: inner.me,
            },
            EventBody::Channel {
                id: rand::random(),
                kind: ChannelKind::Text,
                name: "general".into(),
            },
            EventBody::Channel {
                id: rand::random(),
                kind: ChannelKind::Voice,
                name: "General".into(),
            },
            EventBody::Admit {
                member: inner.me,
                name: my_name,
            },
        ] {
            inner.append_room(&room, body)?;
        }
        Ok(inner.room_view(&room))
    }

    /// Asks to join the room whose invite code (its public key) is `code`.
    pub async fn join_room(&self, code: &str) -> Result<RoomView> {
        let inner = &self.0;
        inner.require_name()?;
        let id: RoomId = code
            .trim()
            .parse()
            .map_err(|_| anyhow!("that is not a valid invite code"))?;
        ensure!(id != inner.me, "that is your own ID, not a chatroom invite");
        let existing = lock(&inner.rooms).get(&id).cloned();
        if let Some(room) = existing {
            let status = lock(&room.state).status;
            match status {
                Status::Joined => bail!("you are already in this chatroom"),
                Status::Pending => return Ok(inner.room_view(&room)),
                // Start over with a clean slate and ask again.
                Status::Denied | Status::Removed => self.leave_room(&id.to_string()).await?,
            }
        }
        let row = RoomRow {
            id,
            secret: None,
            name: "Joining…".into(),
            status: Status::Pending.as_str().into(),
            owner: None,
            my_admit: None,
        };
        lock(&inner.store).put_room(&row, now_ms())?;
        let room = inner.load_room(row).await?;
        inner.emit_room(&room);
        Ok(inner.room_view(&room))
    }

    /// Forgets a room locally. If we own it, nobody new can join afterwards.
    pub async fn leave_room(&self, room: &str) -> Result<()> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        let Some(room) = lock(&self.0.rooms).remove(&id) else {
            return Ok(());
        };
        self.0.teardown(&room).await;
        lock(&self.0.store).delete_room(&id)?;
        let _ = self.0.ui.send(UiEvent::RoomRemoved {
            room_id: id.to_string(),
        });
        Ok(())
    }

    pub fn approve_join(&self, room: &str, requester: &str) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can approve requests");
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        let (name, room_name) = {
            let st = lock(&room.state);
            ensure!(
                st.active_count() < MAX_MEMBERS,
                "this chatroom is full ({MAX_MEMBERS} members)"
            );
            let req = st
                .join_requests
                .iter()
                .find(|r| r.requester == requester)
                .context("no such join request")?;
            (req.name.clone(), st.name.clone())
        };
        inner.append_room(
            &room,
            EventBody::Admit {
                member: requester,
                name,
            },
        )?;
        let admit = lock(&room.state)
            .admits
            .get(&requester)
            .cloned()
            .context("admission was not recorded")?;
        inner.close_request(
            &room,
            &requester,
            JoinReply::Approved {
                admit,
                owner: inner.me,
                room_name,
            },
        )
    }

    pub fn deny_join(&self, room: &str, requester: &str) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can deny requests");
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        self.0.close_request(&room, &requester, JoinReply::Denied)
    }

    pub fn remove_member(&self, room: &str, member: &str) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can remove members");
        let member: PublicKey = member.parse().map_err(|_| anyhow!("bad id"))?;
        ensure!(member != inner.me, "you cannot remove yourself");
        let upto = {
            let st = lock(&room.state);
            ensure!(st.is_active(&member), "not a member");
            st.head(&member)
        };
        inner.append_room(&room, EventBody::Remove { member, upto })
    }

    pub fn create_channel(&self, room: &str, kind: ChannelKind, name: &str) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can add channels");
        let name = name.trim().to_string();
        check_name(&name)?;
        let id = loop {
            let id: ChannelId = rand::random();
            if !lock(&room.state).channels.iter().any(|c| c.id == id) {
                break id;
            }
        };
        self.0
            .append_room(&room, EventBody::Channel { id, kind, name })
    }

    pub fn send_message(&self, room: &str, channel: ChannelId, text: &str) -> Result<()> {
        let room = self.0.room(room)?;
        let text = text.trim().to_string();
        ensure!(!text.is_empty(), "message is empty");
        ensure!(
            text.chars().count() <= MAX_TEXT_LEN,
            "message is longer than {MAX_TEXT_LEN} characters"
        );
        ensure!(
            lock(&room.state)
                .channels
                .iter()
                .any(|c| c.id == channel && c.kind == ChannelKind::Text),
            "no such text channel"
        );
        self.0
            .append_own(&room, EventBody::Message { channel, text })
    }

    /// A page of messages ending just before `before` (a message's `ts` and `id`), or the
    /// newest page.
    pub fn messages(
        &self,
        room: &str,
        channel: ChannelId,
        before: Option<(u64, String)>,
        limit: usize,
    ) -> Result<Vec<MessageView>> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        lock(&self.0.store).messages(&id, channel, before, limit.clamp(1, 500))
    }

    pub fn voice_join(&self, room: &str, channel: ChannelId) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        {
            let st = lock(&room.state);
            ensure!(st.status == Status::Joined, "not a member of this chatroom");
            ensure!(
                st.channels
                    .iter()
                    .any(|c| c.id == channel && c.kind == ChannelKind::Voice),
                "no such voice channel"
            );
        }
        let previous = {
            let mut v = lock(&inner.voice);
            let previous = v.at.replace((room.id, channel));
            v.seq = 0;
            previous
        };
        if let Some((old, _)) = previous.filter(|(old, _)| *old != room.id) {
            if let Some(old) = lock(&inner.rooms).get(&old).cloned() {
                inner.announce_voice(&old);
            }
        }
        inner.announce_voice(&room);
        inner.emit_my_voice();
        Ok(())
    }

    pub fn voice_leave(&self) {
        let inner = &self.0;
        let previous = lock(&inner.voice).at.take();
        if let Some((room, _)) = previous {
            if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
                inner.announce_voice(&room);
            }
            inner.emit_my_voice();
        }
    }

    pub fn voice_set_muted(&self, muted: bool) {
        let inner = &self.0;
        let at = {
            let mut v = lock(&inner.voice);
            v.muted = muted;
            v.at
        };
        if let Some((room, _)) = at {
            if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
                inner.announce_voice(&room);
            }
        }
        inner.emit_my_voice();
    }

    /// Sends one encoded audio frame to everyone in our voice channel.
    pub fn voice_send(&self, frame: &[u8]) {
        let inner = &self.0;
        let (room, channel, seq) = {
            let mut v = lock(&inner.voice);
            let Some((room, channel)) = v.at else { return };
            if v.muted {
                return;
            }
            v.seq = v.seq.wrapping_add(1);
            (room, channel, v.seq)
        };
        let Some(room) = lock(&inner.rooms).get(&room).cloned() else {
            return;
        };
        let mut buf = Vec::with_capacity(frame.len() + 5);
        buf.push(VOICE_TAG);
        buf.extend_from_slice(&seq.to_le_bytes());
        buf.extend_from_slice(frame);
        let buf = Bytes::from(buf);
        for peer in lock(&room.peers).values() {
            if peer.voice == Some(channel) {
                let _ = peer.conn.send_datagram(buf.clone());
            }
        }
    }
}

impl Inner {
    fn profile(&self) -> ProfileView {
        ProfileView {
            id: self.me.to_string(),
            name: lock(&self.name).clone(),
        }
    }

    fn require_name(&self) -> Result<String> {
        lock(&self.name)
            .clone()
            .context("set up your profile name first")
    }

    fn room(&self, id: &str) -> Result<Arc<Room>> {
        let id: RoomId = id.parse().map_err(|_| anyhow!("bad room id"))?;
        lock(&self.rooms)
            .get(&id)
            .cloned()
            .context("no such chatroom")
    }

    fn my_voice_view(&self) -> Option<MyVoiceView> {
        let v = lock(&self.voice);
        v.at.map(|(room, channel)| MyVoiceView {
            room: room.to_string(),
            channel,
            muted: v.muted,
        })
    }

    fn emit_my_voice(&self) {
        let _ = self.ui.send(UiEvent::MyVoice {
            voice: self.my_voice_view(),
        });
    }

    fn room_view(&self, room: &Room) -> RoomView {
        let online: HashSet<PublicKey> = lock(&room.peers).keys().copied().collect();
        let mut voice: Vec<VoiceParticipant> = lock(&room.peers)
            .iter()
            .filter_map(|(id, p)| {
                p.voice.map(|channel| VoiceParticipant {
                    id: id.to_string(),
                    channel,
                    muted: p.muted,
                })
            })
            .collect();
        {
            let v = lock(&self.voice);
            if let Some((_, channel)) = v.at.filter(|(r, _)| *r == room.id) {
                voice.push(VoiceParticipant {
                    id: self.me.to_string(),
                    channel,
                    muted: v.muted,
                });
            }
        }
        voice.sort_by(|a, b| a.id.cmp(&b.id));
        let st = lock(&room.state);
        let joined = st.status == Status::Joined;
        RoomView {
            id: room.id.to_string(),
            name: st.name.clone(),
            status: st.status.as_str().into(),
            is_owner: room.secret.is_some(),
            channels: st.channels.clone(),
            members: st
                .members
                .iter()
                .map(|(id, m)| MemberView {
                    id: id.to_string(),
                    name: m.name.clone(),
                    active: m.active,
                    online: joined && m.active && (*id == self.me || online.contains(id)),
                    is_owner: st.owner == Some(*id),
                })
                .collect(),
            join_requests: st
                .join_requests
                .iter()
                .map(|r| JoinRequestView {
                    id: r.requester.to_string(),
                    name: r.name.clone(),
                    ts: r.ts,
                })
                .collect(),
            voice: if joined { voice } else { Vec::new() },
        }
    }

    fn emit_room(&self, room: &Room) {
        let _ = self.ui.send(UiEvent::Room {
            room: self.room_view(room),
        });
    }

    fn persist_room(&self, room: &Room) -> Result<()> {
        let row = {
            let st = lock(&room.state);
            RoomRow {
                id: room.id,
                secret: room.secret.as_ref().map(|s| s.to_bytes()),
                name: st.name.clone(),
                status: st.status.as_str().into(),
                owner: st.owner,
                my_admit: st.admits.get(&self.me).cloned(),
            }
        };
        lock(&self.store).put_room(&row, now_ms())
    }

    /// Rebuilds a room from disk and starts whatever it needs: the join endpoint if we own
    /// it, the dial loop if we are a member, the join loop if we are still waiting.
    async fn load_room(self: &Arc<Self>, row: RoomRow) -> Result<Arc<Room>> {
        let mut st = RoomState::new(Status::parse(&row.status), row.name.clone(), row.owner);
        {
            let store = lock(&self.store);
            for ev in store.all_events(&row.id)? {
                if let Ok(event) = postcard::from_bytes::<Event>(&ev.payload) {
                    st.reduce(&ev, &event, u64::MAX);
                }
            }
            st.join_requests = store.join_requests(&row.id)?;
        }
        // The log may not have caught up with these yet.
        st.name = row.name.clone();
        if st.owner.is_none() {
            st.owner = row.owner;
        }
        if let Some(admit) = row.my_admit {
            st.admits.entry(self.me).or_insert(admit);
        }
        let status = st.status;
        let room = Arc::new(Room {
            id: row.id,
            secret: row.secret.map(|s| SecretKey::from_bytes(&s)),
            state: Mutex::new(st),
            peers: Mutex::new(HashMap::new()),
            dialing: Mutex::new(HashSet::new()),
            dial_backoff: Mutex::new(HashMap::new()),
            waiters: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            router: Mutex::new(None),
            poke: Notify::new(),
            append: Mutex::new(()),
        });
        lock(&self.rooms).insert(room.id, room.clone());

        if let Some(secret) = &room.secret {
            let endpoint = bind_endpoint(&self.net, secret.clone()).await?;
            let router = Router::builder(endpoint)
                .accept(
                    ALPN_JOIN,
                    JoinProto {
                        inner: Arc::downgrade(self),
                        room: Arc::downgrade(&room),
                    },
                )
                .spawn();
            *lock(&room.router) = Some(router);
        }
        match status {
            Status::Joined => self.start_dialing(&room),
            Status::Pending => {
                let (inner, r) = (self.clone(), room.clone());
                let task = tokio::spawn(async move { inner.join_loop(r).await });
                lock(&room.tasks).push(task.abort_handle());
            }
            Status::Denied | Status::Removed => {}
        }
        Ok(room)
    }

    fn start_dialing(self: &Arc<Self>, room: &Arc<Room>) {
        let (inner, r) = (self.clone(), room.clone());
        let task = tokio::spawn(async move { inner.dial_loop(r).await });
        lock(&room.tasks).push(task.abort_handle());
    }

    /// Stops all activity for a room. Its data stays on disk.
    async fn teardown(&self, room: &Room) {
        self.stop_network(room);
        let router = lock(&room.router).take();
        if let Some(router) = router {
            let _ = router.shutdown().await;
        }
    }

    fn stop_network(&self, room: &Room) {
        for task in lock(&room.tasks).drain(..) {
            task.abort();
        }
        for (_, peer) in lock(&room.peers).drain() {
            peer.conn.close(0u32.into(), b"leaving");
        }
        lock(&room.waiters).clear();
        let was_here = {
            let mut v = lock(&self.voice);
            if v.at.is_some_and(|(r, _)| r == room.id) {
                v.at = None;
                true
            } else {
                false
            }
        };
        if was_here {
            self.emit_my_voice();
        }
    }

    // -----------------------------------------------------------------------------------
    // The event log

    /// Appends an event signed with the room key. Owner only.
    fn append_room(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        let secret = room.secret.as_ref().context("not the owner")?;
        let _guard = lock(&room.append);
        let seq = lock(&room.state).head(&room.id);
        let event = Event { ts: now_ms(), body };
        let ev = SignedEvent::create(&room.id, secret, seq, &event)?;
        self.apply(room, ev, None)?;
        Ok(())
    }

    /// Appends an event signed with our own key.
    fn append_own(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        let _guard = lock(&room.append);
        let seq = {
            let st = lock(&room.state);
            ensure!(st.status == Status::Joined, "not a member of this chatroom");
            let me = st
                .member(&self.me)
                .filter(|m| m.active)
                .context("still syncing with the chatroom, try again in a moment")?;
            let seq = st.head(&self.me);
            ensure!(
                seq >= me.min_seq,
                "still syncing with the chatroom, try again in a moment"
            );
            seq
        };
        let event = Event { ts: now_ms(), body };
        let ev = SignedEvent::create(&room.id, &self.secret, seq, &event)?;
        self.apply(room, ev, None)?;
        Ok(())
    }

    /// Validates an event, stores it, updates the room, tells the UI and passes it on to
    /// every connected member except the one it came from.
    fn apply(
        self: &Arc<Self>,
        room: &Arc<Room>,
        ev: SignedEvent,
        source: Option<PublicKey>,
    ) -> Result<Applied> {
        let effects = {
            let mut st = lock(&room.state);
            let event = match st.check(&room.id, &ev)? {
                Check::New(event) => event,
                Check::Dup => return Ok(Applied::Dup),
                Check::Gap => return Ok(Applied::Gap),
            };
            let store = lock(&self.store);
            store.insert_event(&room.id, &ev)?;
            let effects = st.reduce(&ev, &event, now_ms());
            for effect in &effects {
                match effect {
                    Effect::Message(msg) => {
                        store.insert_message(&room.id, &ev.author, ev.seq, msg)?
                    }
                    Effect::Trim { member, from } => {
                        store.trim_author(&room.id, member, *from)?
                    }
                    _ => {}
                }
            }
            effects
        };

        for (id, peer) in lock(&room.peers).iter() {
            if Some(*id) != source {
                let _ = peer.tx.send(PeerMsg::Events(vec![ev.clone()]));
            }
        }

        let mut changed = false;
        for effect in effects {
            match effect {
                Effect::Message(message) => {
                    let _ = self.ui.send(UiEvent::Message {
                        room_id: room.id.to_string(),
                        message,
                    });
                }
                Effect::Trim { .. } => {}
                Effect::Changed => changed = true,
                Effect::Admitted(member) => {
                    changed = true;
                    lock(&room.dial_backoff).remove(&member);
                    room.poke.notify_one();
                }
                Effect::Removed(member) => {
                    changed = true;
                    // Someone who was removed and let back in sees their old removal again
                    // while catching up. Only one newer than our admission counts.
                    let stale = member == self.me
                        && lock(&room.state)
                            .admits
                            .get(&self.me)
                            .is_some_and(|a| a.seq > ev.seq);
                    if stale {
                    } else if member == self.me {
                        lock(&room.state).status = Status::Removed;
                        // Leave a moment for the event to reach the others through us.
                        let (inner, r) = (self.clone(), room.clone());
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            inner.stop_network(&r);
                            inner.emit_room(&r);
                        });
                    } else {
                        // Let them hear about it, then hang up.
                        let r = room.clone();
                        let inner = self.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            let peer = lock(&r.peers).remove(&member);
                            if let Some(peer) = peer {
                                peer.conn.close(0u32.into(), b"removed");
                                inner.emit_room(&r);
                            }
                        });
                    }
                }
            }
        }
        if changed {
            if let Err(err) = self.persist_room(room) {
                warn!("failed to save room: {err:#}");
            }
            self.emit_room(room);
        }
        Ok(Applied::New)
    }

    fn heads(&self, room: &Room) -> Vec<(PublicKey, u64)> {
        lock(&room.state)
            .heads
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect()
    }

    /// Everything we have that a peer reporting `theirs` does not, in sendable batches. The
    /// room's own events go first: they are what makes the rest acceptable.
    fn missing_for(&self, room: &Room, theirs: &[(PublicKey, u64)]) -> Result<Vec<Vec<SignedEvent>>> {
        let theirs: HashMap<_, _> = theirs.iter().copied().collect();
        let mut mine = self.heads(room);
        mine.sort_by_key(|(author, _)| (*author != room.id, *author));
        let store = lock(&self.store);
        let mut batches = Vec::new();
        for (author, head) in mine {
            let mut from = theirs.get(&author).copied().unwrap_or(0);
            while from < head {
                let batch = store.events_from(&room.id, &author, from, EVENT_BATCH)?;
                let Some(last) = batch.last() else { break };
                from = last.seq + 1;
                batches.push(batch);
            }
        }
        Ok(batches)
    }

    // -----------------------------------------------------------------------------------
    // Member connections

    async fn dial_loop(self: Arc<Self>, room: Arc<Room>) {
        let mut tick = 0u32;
        loop {
            let mut targets: HashSet<PublicKey> = {
                let st = lock(&room.state);
                st.members
                    .iter()
                    .filter(|(_, m)| m.active)
                    .map(|(id, _)| *id)
                    .chain(st.owner)
                    .collect()
            };
            targets.remove(&self.me);
            for id in lock(&room.peers).keys() {
                targets.remove(id);
            }
            let now = Instant::now();
            for target in targets {
                let ready = lock(&room.dial_backoff)
                    .get(&target)
                    .is_none_or(|(_, at)| *at <= now);
                if !ready || !lock(&room.dialing).insert(target) {
                    continue;
                }
                let (inner, r) = (self.clone(), room.clone());
                tokio::spawn(async move {
                    let started = Instant::now();
                    let res = inner.dial_peer(&r, target).await;
                    lock(&r.dialing).remove(&target);
                    let connected = lock(&r.peers).contains_key(&target);
                    let mut backoff = lock(&r.dial_backoff);
                    if connected || started.elapsed() > Duration::from_secs(60) {
                        backoff.remove(&target);
                    } else {
                        if let Err(err) = res {
                            debug!(me = %inner.me.fmt_short(), peer = %target.fmt_short(), "dial failed: {err:#}");
                        }
                        let entry = backoff.entry(target).or_insert((0, Instant::now()));
                        entry.0 = (entry.0 + 1).min(4);
                        entry.1 = Instant::now() + Duration::from_secs(4 << entry.0);
                    }
                });
            }
            // Occasionally compare notes with everyone, in case a forwarded event got lost.
            tick += 1;
            if tick.is_multiple_of(12) {
                let heads = self.heads(&room);
                for peer in lock(&room.peers).values() {
                    let _ = peer.tx.send(PeerMsg::Have {
                        heads: heads.clone(),
                    });
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(DIAL_TICK) => {}
                _ = room.poke.notified() => {}
            }
        }
    }

    fn my_admit(&self, room: &Room) -> Result<SignedEvent> {
        lock(&room.state)
            .admits
            .get(&self.me)
            .cloned()
            .context("no proof of membership for this room")
    }

    /// Whether the other end of a connection has shown it belongs to the room.
    fn check_hello(&self, room: &Room, peer: &PublicKey, hello: &PeerMsg) -> Result<()> {
        let PeerMsg::Hello { room: id, admit } = hello else {
            bail!("expected hello");
        };
        ensure!(*id == room.id, "hello for a different room");
        admit.verify_admit(&room.id, peer)?;
        let st = lock(&room.state);
        ensure!(st.status == Status::Joined, "not in this room ourselves");
        // An admission older than what we have seen of the room's log only counts if the
        // member has not been removed since. A newer one we simply have not synced yet.
        ensure!(
            admit.seq >= st.head(&room.id) || st.is_active(peer),
            "peer is no longer a member"
        );
        Ok(())
    }

    async fn dial_peer(self: &Arc<Self>, room: &Arc<Room>, peer: PublicKey) -> Result<()> {
        let admit = self.my_admit(room)?;
        let conn = timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, ALPN_PEER))
            .await
            .context("timed out")??;
        let hello = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(
                &mut send,
                &PeerMsg::Hello {
                    room: room.id,
                    admit,
                },
            )
            .await?;
            let hello: PeerMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")?;
        let (send, recv, hello) = match hello {
            Ok(v) => v,
            Err(err) => {
                conn.close(1u32.into(), b"handshake failed");
                return Err(err);
            }
        };
        if let Err(err) = self.check_hello(room, &peer, &hello) {
            conn.close(1u32.into(), b"not a member");
            return Err(err);
        }
        self.run_peer(room, conn, send, recv, peer, true).await;
        Ok(())
    }

    async fn accept_peer(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let peer = conn.remote_id();
        let (mut send, mut recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let hello: PeerMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")??;
        let PeerMsg::Hello { room: id, .. } = &hello else {
            bail!("expected hello");
        };
        let room = lock(&self.rooms)
            .get(id)
            .cloned()
            .context("unknown room")?;
        self.check_hello(&room, &peer, &hello)?;
        let admit = self.my_admit(&room)?;
        write_frame(
            &mut send,
            &PeerMsg::Hello {
                room: room.id,
                admit,
            },
        )
        .await?;
        let _ = &mut recv;
        self.run_peer(&room, conn, send, recv, peer, false).await;
        Ok(())
    }

    /// Runs an authenticated member connection until it ends.
    async fn run_peer(
        self: &Arc<Self>,
        room: &Arc<Room>,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        peer: PublicKey,
        we_dialed: bool,
    ) {
        let conn_id = self.conn_ids.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<PeerMsg>();
        {
            // Both sides may have dialled at once. Each keeps the connection opened by
            // whichever of the two has the smaller id, so they agree on the survivor.
            let mut peers = lock(&room.peers);
            if let Some(old) = peers.get(&peer) {
                let dialer = |we: bool| if we { self.me } else { peer };
                if dialer(we_dialed) > dialer(old.we_dialed) {
                    conn.close(0u32.into(), b"duplicate");
                    return;
                }
                old.conn.close(0u32.into(), b"duplicate");
            }
            peers.insert(
                peer,
                Peer {
                    conn_id,
                    conn: conn.clone(),
                    tx: tx.clone(),
                    we_dialed,
                    voice: None,
                    muted: false,
                },
            );
        }
        lock(&room.dial_backoff).remove(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), we_dialed, "peer connected");
        let _ = tx.send(PeerMsg::Have {
            heads: self.heads(room),
        });
        if let Some(msg) = self.voice_msg(room) {
            let _ = tx.send(msg);
        }
        self.emit_room(room);

        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if write_frame(&mut send, &msg).await.is_err() {
                    break;
                }
            }
        });
        let datagrams = {
            let (inner, r, conn) = (self.clone(), room.clone(), conn.clone());
            tokio::spawn(async move {
                while let Ok(data) = conn.read_datagram().await {
                    inner.on_datagram(&r, peer, data);
                }
            })
        };

        let mut last_gap_request = Instant::now() - Duration::from_secs(60);
        loop {
            let msg: PeerMsg = match read_frame(&mut recv).await {
                Ok(msg) => msg,
                Err(_) => break,
            };
            match msg {
                PeerMsg::Hello { .. } => break,
                PeerMsg::Have { heads } => {
                    if heads.len() > 4096 {
                        break;
                    }
                    match self.missing_for(room, &heads) {
                        Ok(batches) => {
                            for batch in batches {
                                let _ = tx.send(PeerMsg::Events(batch));
                            }
                        }
                        Err(err) => warn!("failed to read events: {err:#}"),
                    }
                }
                PeerMsg::Events(events) => {
                    let mut gap = false;
                    for ev in events {
                        match self.apply(room, ev, Some(peer)) {
                            Ok(Applied::Gap) => gap = true,
                            Ok(_) => {}
                            Err(err) => debug!("rejected event: {err:#}"),
                        }
                    }
                    if gap && last_gap_request.elapsed() > Duration::from_secs(2) {
                        last_gap_request = Instant::now();
                        let _ = tx.send(PeerMsg::Have {
                            heads: self.heads(room),
                        });
                    }
                }
                PeerMsg::Voice { channel, muted } => {
                    if let Some(p) = lock(&room.peers).get_mut(&peer) {
                        if p.conn_id == conn_id {
                            p.voice = channel;
                            p.muted = muted;
                        }
                    }
                    self.emit_room(room);
                }
            }
        }

        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), "peer disconnected");
        writer.abort();
        datagrams.abort();
        conn.close(0u32.into(), b"bye");
        let removed = {
            let mut peers = lock(&room.peers);
            if peers.get(&peer).is_some_and(|p| p.conn_id == conn_id) {
                peers.remove(&peer);
                true
            } else {
                false
            }
        };
        if removed {
            self.emit_room(room);
        }
    }

    // -----------------------------------------------------------------------------------
    // Voice

    fn voice_msg(&self, room: &Room) -> Option<PeerMsg> {
        let v = lock(&self.voice);
        v.at.filter(|(r, _)| *r == room.id)
            .map(|(_, channel)| PeerMsg::Voice {
                channel: Some(channel),
                muted: v.muted,
            })
    }

    /// Tells a room's members where we are in voice, or that we are not.
    fn announce_voice(&self, room: &Room) {
        let msg = self.voice_msg(room).unwrap_or(PeerMsg::Voice {
            channel: None,
            muted: false,
        });
        for peer in lock(&room.peers).values() {
            let _ = peer.tx.send(msg.clone());
        }
        self.emit_room(room);
    }

    fn on_datagram(&self, room: &Room, peer: PublicKey, data: Bytes) {
        if data.len() < 6 || data[0] != VOICE_TAG {
            return;
        }
        let Some((_, channel)) = lock(&self.voice).at.filter(|(r, _)| *r == room.id) else {
            return;
        };
        let same_channel = lock(&room.peers)
            .get(&peer)
            .is_some_and(|p| p.voice == Some(channel));
        if !same_channel {
            return;
        }
        let seq = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        let _ = self.voice_tx.try_send(VoicePacket {
            peer,
            seq,
            data: data.slice(5..),
        });
    }

    // -----------------------------------------------------------------------------------
    // Joining

    /// Owner side of a join request arriving on the room's endpoint.
    async fn accept_join(self: &Arc<Self>, room: &Arc<Room>, conn: Connection) -> Result<()> {
        let requester = conn.remote_id();
        let (mut send, req) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let req: JoinRequest = read_frame(&mut recv).await?;
            anyhow::Ok((send, req))
        })
        .await
        .context("handshake timed out")??;
        let name = req.name.trim().to_string();
        check_name(&name)?;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let first = {
            let mut st = lock(&room.state);
            let room_name = st.name.clone();
            if st.is_active(&requester) {
                // Already in, perhaps on a fresh install: hand the proof over again.
                match st.admits.get(&requester).cloned() {
                    Some(admit) => JoinReply::Approved {
                        admit,
                        owner: self.me,
                        room_name,
                    },
                    None => JoinReply::Denied,
                }
            } else {
                let known = st.join_requests.iter().any(|r| r.requester == requester);
                if !known && st.join_requests.len() >= MAX_JOIN_REQUESTS {
                    JoinReply::Denied
                } else {
                    let row = JoinRequestRow {
                        requester,
                        name,
                        ts: now_ms(),
                    };
                    lock(&self.store).put_join_request(&room.id, &row)?;
                    match st.join_requests.iter_mut().find(|r| r.requester == requester) {
                        Some(r) => r.name = row.name,
                        None => st.join_requests.push(row),
                    }
                    let mut waiters = lock(&room.waiters);
                    let list = waiters.entry(requester).or_default();
                    list.retain(|w: &mpsc::UnboundedSender<JoinReply>| !w.is_closed());
                    list.push(tx);
                    JoinReply::Info { room_name }
                }
            }
        };
        write_frame(&mut send, &first).await?;
        if matches!(first, JoinReply::Info { .. }) {
            self.emit_room(room);
            tokio::select! {
                reply = rx.recv() => {
                    if let Some(reply) = reply {
                        write_frame(&mut send, &reply).await?;
                    }
                }
                _ = conn.closed() => return Ok(()),
            }
        }
        let _ = send.finish();
        let _ = timeout(Duration::from_secs(10), conn.closed()).await;
        Ok(())
    }

    /// Settles a join request: forgets it and answers anyone still waiting on it.
    fn close_request(&self, room: &Room, requester: &PublicKey, reply: JoinReply) -> Result<()> {
        lock(&room.state)
            .join_requests
            .retain(|r| r.requester != *requester);
        lock(&self.store).delete_join_request(&room.id, requester)?;
        for waiter in lock(&room.waiters).remove(requester).unwrap_or_default() {
            let _ = waiter.send(reply.clone());
        }
        self.emit_room(room);
        Ok(())
    }

    /// Joiner side: keeps knocking on the room's endpoint until the owner answers.
    async fn join_loop(self: Arc<Self>, room: Arc<Room>) {
        loop {
            match self.try_join(&room).await {
                Ok(()) => return,
                Err(err) => debug!(room = %room.id.fmt_short(), "join attempt failed: {err:#}"),
            }
            tokio::time::sleep(JOIN_RETRY).await;
        }
    }

    async fn try_join(self: &Arc<Self>, room: &Arc<Room>) -> Result<()> {
        let name = self.require_name()?;
        let conn = timeout(CONNECT_TIMEOUT, self.endpoint.connect(room.id, ALPN_JOIN))
            .await
            .context("timed out")??;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_frame(&mut send, &JoinRequest { name }).await?;
        loop {
            let reply: JoinReply = read_frame(&mut recv).await?;
            debug!(me = %self.me.fmt_short(), ?reply, "join reply");
            let done = match reply {
                JoinReply::Info { room_name } => {
                    if check_name(&room_name).is_ok() {
                        lock(&room.state).name = room_name;
                    }
                    false
                }
                JoinReply::Approved {
                    admit,
                    owner,
                    room_name,
                } => {
                    admit.verify_admit(&room.id, &self.me)?;
                    {
                        let mut st = lock(&room.state);
                        st.status = Status::Joined;
                        st.owner = Some(owner);
                        if check_name(&room_name).is_ok() {
                            st.name = room_name;
                        }
                        st.admits.insert(self.me, admit);
                    }
                    self.start_dialing(room);
                    true
                }
                JoinReply::Denied => {
                    lock(&room.state).status = Status::Denied;
                    true
                }
            };
            self.persist_room(room)?;
            self.emit_room(room);
            if done {
                conn.close(0u32.into(), b"done");
                return Ok(());
            }
        }
    }
}

#[derive(Debug, Clone)]
struct PeerProto(Weak<Inner>);

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Node({})", self.me.fmt_short())
    }
}

impl ProtocolHandler for PeerProto {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Some(inner) = self.0.upgrade() {
            if let Err(err) = inner.accept_peer(conn.clone()).await {
                debug!(peer = %conn.remote_id().fmt_short(), "refused connection: {err:#}");
                conn.close(1u32.into(), b"refused");
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct JoinProto {
    inner: Weak<Inner>,
    room: Weak<Room>,
}

impl std::fmt::Debug for JoinProto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JoinProto")
    }
}

impl ProtocolHandler for JoinProto {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let (Some(inner), Some(room)) = (self.inner.upgrade(), self.room.upgrade()) {
            if let Err(err) = inner.accept_join(&room, conn.clone()).await {
                debug!("join request failed: {err:#}");
                conn.close(1u32.into(), b"refused");
            }
        }
        Ok(())
    }
}
