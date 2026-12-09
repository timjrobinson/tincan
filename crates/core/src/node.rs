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
const BLOB_RETRY: Duration = Duration::from_secs(60);
const BLOB_TIMEOUT: Duration = Duration::from_secs(300);
const LINK_CODE_TTL: Duration = Duration::from_secs(600);
const MAX_SIBLINGS: usize = 16;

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
    /// This device: its endpoint and the author of what it writes.
    me: PublicKey,
    /// Who this device belongs to.
    identity: Mutex<Identity>,
    blob_dir: PathBuf,
    /// When the name was chosen, for settling it between a person's devices.
    name_ts: AtomicU64,
    /// The person's other devices: all we know of, and those connected now.
    known_siblings: Mutex<HashSet<PublicKey>>,
    siblings: Mutex<HashMap<PublicKey, Sibling>>,
    sibling_dialing: Mutex<HashSet<PublicKey>>,
    sibling_backoff: Mutex<HashMap<PublicKey, (u32, Instant)>>,
    profile_poke: Notify,
    /// The code currently on offer to a new device, and when it lapses.
    link_token: Mutex<Option<([u8; 16], Instant)>>,
    tasks: Mutex<Vec<AbortHandle>>,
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

/// A person is a profile key. Their first device uses its own key for that; a device linked
/// later is handed the key and signs itself a certificate with it.
struct Identity {
    profile: SecretKey,
    person: PublicKey,
    cert: Option<DeviceCert>,
}

impl Identity {
    fn new(profile: SecretKey, device: PublicKey) -> Self {
        let person = profile.public();
        let cert = (person != device).then(|| DeviceCert::create(&profile, device));
        Self {
            profile,
            person,
            cert,
        }
    }
}

struct Sibling {
    conn_id: u64,
    conn: Connection,
    tx: mpsc::UnboundedSender<LinkMsg>,
    we_dialed: bool,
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
    /// Wakes the task that fetches missing images.
    blob_poke: Notify,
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

async fn read_frame_bytes(recv: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_FRAME, "frame too large");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    Ok(postcard::from_bytes(&read_frame_bytes(recv).await?)?)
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
        let name_ts = store
            .kv_get("name_ts")?
            .and_then(|b| b.try_into().ok())
            .map(u64::from_le_bytes)
            // A name from before names carried a time still beats having none.
            .unwrap_or(name.is_some() as u64);
        let profile = match store.kv_get("profile")? {
            Some(bytes) => {
                let arr: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| anyhow!("stored profile key is corrupt"))?;
                SecretKey::from_bytes(&arr)
            }
            None => secret.clone(),
        };
        let rows = store.rooms()?;
        // Rooms from before devices could be linked: anything decided since outranks them.
        let listed: HashSet<RoomId> = store.profile_rooms()?.iter().map(|r| r.0).collect();
        for row in rows.iter().filter(|r| !listed.contains(&r.id)) {
            store.put_profile_room(&row.id, true, 1)?;
        }
        let known_siblings: HashSet<PublicKey> = store.siblings()?.into_iter().collect();
        let blob_dir = config.data_dir.join("images");
        std::fs::create_dir_all(&blob_dir)?;

        let endpoint = bind_endpoint(&config.net, secret.clone()).await?;
        let (ui, _) = broadcast::channel(1024);
        let (voice_tx, voice_rx) = mpsc::channel(256);
        let inner = Arc::new(Inner {
            me: secret.public(),
            identity: Mutex::new(Identity::new(profile, secret.public())),
            blob_dir,
            name_ts: AtomicU64::new(name_ts),
            known_siblings: Mutex::new(known_siblings),
            siblings: Mutex::new(HashMap::new()),
            sibling_dialing: Mutex::new(HashSet::new()),
            sibling_backoff: Mutex::new(HashMap::new()),
            profile_poke: Notify::new(),
            link_token: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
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
            .accept(ALPN_LINK, LinkProto(Arc::downgrade(&inner)))
            .spawn();
        let _ = inner.router.set(router);

        for row in rows {
            let id = row.id;
            if let Err(err) = inner.load_room(row).await {
                warn!(room = %id.fmt_short(), "failed to load room: {err:#}");
            }
        }
        let task = tokio::spawn(inner.clone().profile_loop());
        lock(&inner.tasks).push(task.abort_handle());
        Ok(Node(inner))
    }

    pub async fn shutdown(&self) {
        for task in lock(&self.0.tasks).drain(..) {
            task.abort();
        }
        for (_, sibling) in lock(&self.0.siblings).drain() {
            sibling.conn.close(0u32.into(), b"leaving");
        }
        let rooms: Vec<_> = lock(&self.0.rooms).drain().map(|(_, r)| r).collect();
        for room in rooms {
            self.0.teardown(&room).await;
        }
        if let Some(router) = self.0.router.get() {
            let _ = router.shutdown().await;
        }
    }

    /// This device's key.
    pub fn id(&self) -> PublicKey {
        self.0.me
    }

    /// The person this device belongs to: the same on all of their devices.
    pub fn person(&self) -> PublicKey {
        self.0.person()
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
        let ts = now_ms().max(self.0.name_ts.load(Ordering::Relaxed) + 1);
        self.0.adopt_name(name, ts)?;
        self.0.broadcast_profile();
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
        {
            let store = lock(&inner.store);
            store.put_room(&row, now_ms())?;
            store.put_profile_room(&id, true, now_ms())?;
        }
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
        inner.broadcast_profile();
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
                Status::Denied | Status::Removed => inner.forget_room(&id).await?,
            }
        }
        lock(&inner.store).put_profile_room(&id, true, now_ms())?;
        let room = inner.start_join(id).await?;
        inner.broadcast_profile();
        Ok(inner.room_view(&room))
    }

    /// Forgets a room, here and on this person's other devices. If we own it, nobody new can
    /// join afterwards.
    pub async fn leave_room(&self, room: &str) -> Result<()> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        lock(&self.0.store).put_profile_room(&id, false, now_ms())?;
        self.0.forget_room(&id).await?;
        self.0.broadcast_profile();
        Ok(())
    }

    pub fn approve_join(&self, room: &str, requester: &str) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can approve requests");
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        let (requests, room_name) = {
            let st = lock(&room.state);
            let req = st
                .join_requests
                .iter()
                .find(|r| r.requester == requester)
                .context("no such join request")?;
            if st.person_active(&req.person) {
                ensure!(
                    st.devices_of(&req.person).len() < MAX_DEVICES,
                    "they already have {MAX_DEVICES} devices in this chatroom"
                );
            } else {
                ensure!(
                    st.active_people() < MAX_MEMBERS,
                    "this chatroom is full ({MAX_MEMBERS} members)"
                );
            }
            // Saying yes to a person covers any other device of theirs that is waiting.
            let mut requests = vec![req.clone()];
            requests.extend(
                st.join_requests
                    .iter()
                    .filter(|r| r.person == req.person && r.requester != requester)
                    .take(MAX_DEVICES - 1)
                    .cloned(),
            );
            (requests, st.name.clone())
        };
        for req in requests {
            let admit = inner.admit(&room, req.requester, req.person, req.name)?;
            inner.close_request(
                &room,
                &req.requester,
                JoinReply::Approved {
                    admit,
                    owner: inner.me,
                    room_name: room_name.clone(),
                },
            )?;
        }
        Ok(())
    }

    pub fn deny_join(&self, room: &str, requester: &str) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can deny requests");
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        self.0.close_request(&room, &requester, JoinReply::Denied)
    }

    /// Removes a person, which means every device of theirs.
    pub fn remove_member(&self, room: &str, member: &str) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can remove members");
        let person: PublicKey = member.parse().map_err(|_| anyhow!("bad id"))?;
        ensure!(person != inner.person(), "you cannot remove yourself");
        let devices = lock(&room.state).devices_of(&person);
        ensure!(!devices.is_empty(), "not a member");
        for member in devices {
            let upto = lock(&room.state).head(&member);
            inner.append_room(&room, EventBody::Remove { member, upto })?;
        }
        Ok(())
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

    /// Posts a picture, with an optional caption. `width` and `height` only reserve space for
    /// it in the conversation before it has loaded.
    pub fn send_image(
        &self,
        room: &str,
        channel: ChannelId,
        data: &[u8],
        width: u32,
        height: u32,
        text: &str,
    ) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        let text = text.trim().to_string();
        ensure!(
            text.chars().count() <= MAX_TEXT_LEN,
            "caption is longer than {MAX_TEXT_LEN} characters"
        );
        ensure!(
            !data.is_empty() && data.len() <= MAX_IMAGE_BYTES,
            "images can be up to {} MB",
            MAX_IMAGE_BYTES / (1024 * 1024)
        );
        ensure!(
            image_mime(data).is_some(),
            "only PNG, JPEG, GIF and WebP images can be sent"
        );
        ensure!(
            lock(&room.state)
                .channels
                .iter()
                .any(|c| c.id == channel && c.kind == ChannelKind::Text),
            "no such text channel"
        );
        let hash = *blake3::hash(data).as_bytes();
        inner.write_blob(&hash, data)?;
        inner.append_own(
            &room,
            EventBody::Image {
                channel,
                hash,
                size: data.len() as u32,
                width: width.clamp(1, 16384),
                height: height.clamp(1, 16384),
                text,
            },
        )
    }

    /// An image's type and bytes, once it has arrived.
    pub async fn image(&self, room: &str, hash: &str) -> Result<(&'static str, Vec<u8>)> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        let hash: BlobHash = from_hex(hash).context("bad image id")?;
        let have = lock(&self.0.store)
            .blob_ref(&id, &hash)?
            .is_some_and(|(_, have)| have);
        ensure!(have, "this image has not arrived yet");
        let data = tokio::fs::read(self.0.blob_path(&hash)).await?;
        let mime = image_mime(&data).context("not an image")?;
        Ok((mime, data))
    }

    /// Makes a one-time code that turns a new device into another device of this person.
    /// Valid for ten minutes, or until a new one is made.
    pub fn link_start(&self) -> Result<String> {
        let inner = &self.0;
        inner.require_name()?;
        ensure!(
            lock(&inner.known_siblings).len() + 1 < MAX_DEVICES,
            "this profile already has {MAX_DEVICES} devices"
        );
        let token: [u8; 16] = rand::random();
        *lock(&inner.link_token) = Some((token, Instant::now() + LINK_CODE_TTL));
        Ok(format!("{}{}", inner.me, to_hex(&token)))
    }

    pub fn link_cancel(&self) {
        *lock(&self.0.link_token) = None;
    }

    /// Makes this device another device of the person whose device showed `code`. Their name
    /// and chatrooms follow.
    pub async fn link_join(&self, code: &str) -> Result<()> {
        let inner = &self.0;
        // Capitals too: that is how the code is drawn as a QR code.
        let code = code.trim().to_ascii_lowercase();
        let parsed = (code.len() == 96 && code.is_ascii())
            .then(|| Some((code[..64].parse::<PublicKey>().ok()?, from_hex::<16>(&code[64..])?)))
            .flatten();
        let (peer, token) = parsed.context("that is not a valid device code")?;
        ensure!(peer != inner.me, "that code was made on this device");
        ensure!(
            inner.person() == inner.me && lock(&inner.known_siblings).is_empty(),
            "this device is already linked to a profile"
        );
        ensure!(
            lock(&inner.rooms).is_empty(),
            "leave the chatrooms on this device first: linking replaces its profile"
        );
        let conn = timeout(CONNECT_TIMEOUT, inner.endpoint.connect(peer, ALPN_LINK))
            .await
            .ok()
            .and_then(|r| r.ok())
            .context("could not reach the other device. Is Tincan open on it?")?;
        let reply = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &LinkMsg::Claim { token }).await?;
            anyhow::Ok(read_frame::<LinkMsg>(&mut recv).await?)
        })
        .await
        .context("the other device did not answer")??;
        conn.close(0u32.into(), b"done");
        let LinkMsg::Grant { profile } = reply else {
            bail!("that code has expired or was already used. Make a new one on the other device");
        };
        {
            let store = lock(&inner.store);
            store.kv_set("profile", &profile)?;
            // Whatever this device called itself or once left gives way to the profile.
            store.kv_set("name_ts", &0u64.to_le_bytes())?;
            store.clear_profile_rooms()?;
        }
        inner.name_ts.store(0, Ordering::Relaxed);
        *lock(&inner.identity) = Identity::new(SecretKey::from_bytes(&profile), inner.me);
        inner.learn_sibling(peer);
        // The name arrives over the connection the two devices now keep with each other.
        for _ in 0..150 {
            if inner.name_ts.load(Ordering::Relaxed) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = inner.ui.send(UiEvent::Profile {
            me: inner.profile(),
        });
        Ok(())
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
    fn person(&self) -> PublicKey {
        lock(&self.identity).person
    }

    fn profile(&self) -> ProfileView {
        ProfileView {
            id: self.person().to_string(),
            device: self.me.to_string(),
            name: lock(&self.name).clone(),
            devices: lock(&self.known_siblings).len() + 1,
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
        let person = self.person();
        let (online, mut in_voice): (HashSet<PublicKey>, Vec<_>) = {
            let peers = lock(&room.peers);
            (
                peers.keys().copied().collect(),
                peers
                    .iter()
                    .filter_map(|(id, p)| p.voice.map(|channel| (*id, channel, p.muted)))
                    .collect(),
            )
        };
        {
            let v = lock(&self.voice);
            if let Some((_, channel)) = v.at.filter(|(r, _)| *r == room.id) {
                in_voice.push((self.me, channel, v.muted));
            }
        }
        in_voice.sort();
        let st = lock(&room.state);
        let joined = st.status == Status::Joined;
        // One entry per person, however many devices they have.
        let mut members: Vec<(PublicKey, MemberView)> = Vec::new();
        for (id, m) in &st.members {
            let online = joined && m.active && (*id == self.me || online.contains(id));
            let is_owner = st.owner == Some(*id);
            match members.iter_mut().find(|(p, _)| *p == m.person) {
                Some((_, view)) => {
                    view.active |= m.active;
                    view.online |= online;
                    view.is_owner |= is_owner;
                    view.devices += m.active as usize;
                }
                None => members.push((
                    m.person,
                    MemberView {
                        id: m.person.to_string(),
                        name: st.name_of(&m.person).unwrap_or("?").to_string(),
                        active: m.active,
                        online,
                        is_owner,
                        devices: m.active as usize,
                    },
                )),
            }
        }
        RoomView {
            id: room.id.to_string(),
            name: st.name.clone(),
            status: st.status.as_str().into(),
            is_owner: room.secret.is_some(),
            mine: room.secret.is_some()
                || st.owner.is_some_and(|owner| st.person_of(&owner) == person),
            channels: st.channels.clone(),
            members: members.into_iter().map(|(_, view)| view).collect(),
            join_requests: st
                .join_requests
                .iter()
                .map(|r| JoinRequestView {
                    id: r.requester.to_string(),
                    person: r.person.to_string(),
                    name: r.name.clone(),
                    ts: r.ts,
                })
                .collect(),
            voice: in_voice
                .into_iter()
                .filter(|_| joined)
                .map(|(id, channel, muted)| VoiceParticipant {
                    id: id.to_string(),
                    member: st.person_of(&id).to_string(),
                    channel,
                    muted,
                })
                .collect(),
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
            blob_poke: Notify::new(),
            append: Mutex::new(()),
        });
        lock(&self.rooms).insert(room.id, room.clone());
        // A room is one of the places a device finds the person's other devices.
        let person = self.person();
        for device in lock(&room.state).devices_of(&person) {
            self.learn_sibling(device);
        }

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
        let task = tokio::spawn(self.clone().blob_loop(room.clone()));
        lock(&room.tasks).push(task.abort_handle());
    }

    /// Starts asking to get into a room we know only by its id.
    async fn start_join(self: &Arc<Self>, id: RoomId) -> Result<Arc<Room>> {
        let row = RoomRow {
            id,
            secret: None,
            name: "Joining…".into(),
            status: Status::Pending.as_str().into(),
            owner: None,
            my_admit: None,
        };
        lock(&self.store).put_room(&row, now_ms())?;
        let room = self.load_room(row).await?;
        self.emit_room(&room);
        Ok(room)
    }

    /// Drops a room and everything stored for it on this device.
    async fn forget_room(&self, id: &RoomId) -> Result<()> {
        let Some(room) = lock(&self.rooms).remove(id) else {
            return Ok(());
        };
        self.teardown(&room).await;
        let orphans = lock(&self.store).delete_room(id)?;
        for hash in orphans {
            let _ = std::fs::remove_file(self.blob_path(&hash));
        }
        let _ = self.ui.send(UiEvent::RoomRemoved {
            room_id: id.to_string(),
        });
        Ok(())
    }

    /// Records a new name for this person and makes it known in their rooms.
    fn adopt_name(self: &Arc<Self>, name: String, ts: u64) -> Result<()> {
        {
            let store = lock(&self.store);
            store.kv_set("name", name.as_bytes())?;
            store.kv_set("name_ts", &ts.to_le_bytes())?;
        }
        *lock(&self.name) = Some(name);
        self.name_ts.store(ts, Ordering::Relaxed);
        let _ = self.ui.send(UiEvent::Profile { me: self.profile() });
        let rooms: Vec<_> = lock(&self.rooms).values().cloned().collect();
        for room in rooms {
            self.publish_name(&room);
        }
        Ok(())
    }

    /// Posts our name to a room that shows a different one for us.
    fn publish_name(self: &Arc<Self>, room: &Arc<Room>) {
        let Some(name) = lock(&self.name).clone() else {
            return;
        };
        let person = self.person();
        let ts = {
            let st = lock(&room.state);
            if st.status != Status::Joined || !st.is_active(&self.me) {
                return;
            }
            match st.names.get(&person) {
                Some(current) if current.name == name => return,
                // Later than the rename it replaces, whatever the clocks say.
                Some(current) => now_ms().max(current.stamp.0 + 1),
                None => now_ms(),
            }
        };
        if let Err(err) = self.append_own_at(room, EventBody::Profile { name }, ts) {
            debug!("could not publish new name: {err:#}");
        }
    }

    /// Signs someone in with the room key and returns the admission. Owner only.
    fn admit(
        self: &Arc<Self>,
        room: &Arc<Room>,
        device: PublicKey,
        person: PublicKey,
        name: String,
    ) -> Result<SignedEvent> {
        let body = if person == device {
            EventBody::Admit {
                member: device,
                name,
            }
        } else {
            EventBody::AdmitDevice {
                device,
                person,
                name,
            }
        };
        self.append_room(room, body)?;
        lock(&room.state)
            .admits
            .get(&device)
            .cloned()
            .context("admission was not recorded")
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
        self.append_own_at(room, body, now_ms())
    }

    fn append_own_at(self: &Arc<Self>, room: &Arc<Room>, body: EventBody, ts: u64) -> Result<()> {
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
        let event = Event { ts, body };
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
            let mut effects = st.reduce(&ev, &event, now_ms());
            for effect in &mut effects {
                match effect {
                    Effect::Message(msg) => {
                        if let Some(image) = &mut msg.image {
                            if let Some(hash) = from_hex::<32>(&image.hash) {
                                image.available = self.blob_path(&hash).exists();
                                store.put_blob_ref(&room.id, &hash, image.size, image.available)?;
                                if !image.available {
                                    room.blob_poke.notify_one();
                                }
                            }
                        }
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
                    if member == self.me {
                        // The room may know us by an older name. Not from in here: the
                        // caller can be in the middle of a write of its own.
                        let (inner, r) = (self.clone(), room.clone());
                        tokio::spawn(async move { inner.publish_name(&r) });
                    } else if lock(&room.state).person_of(&member) == self.person() {
                        self.learn_sibling(member);
                    }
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
        // Someone new to ask for images we are missing.
        room.blob_poke.notify_one();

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

        // Further streams on the connection are requests for images.
        let streams = {
            let (inner, r, conn) = (self.clone(), room.clone(), conn.clone());
            tokio::spawn(async move {
                while let Ok((send, recv)) = conn.accept_bi().await {
                    let (inner, r) = (inner.clone(), r.clone());
                    tokio::spawn(async move {
                        if let Err(err) = inner.serve_blob(&r, send, recv).await {
                            debug!("image request failed: {err:#}");
                        }
                    });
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
        streams.abort();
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
            let req = JoinRequest::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, req))
        })
        .await
        .context("handshake timed out")??;
        let name = req.name.trim().to_string();
        check_name(&name)?;
        let person = match &req.cert {
            Some(cert) => {
                cert.verify(&requester)?;
                cert.person
            }
            None => requester,
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        // Another device of someone who is already here needs no decision from the owner.
        let known = {
            let st = lock(&room.state);
            person != requester
                && !st.is_active(&requester)
                && st.person_active(&person)
                && st.devices_of(&person).len() < MAX_DEVICES
        };
        if known {
            self.admit(room, requester, person, name.clone())?;
        }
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
                        person,
                        name,
                        ts: now_ms(),
                    };
                    lock(&self.store).put_join_request(&room.id, &row)?;
                    match st.join_requests.iter_mut().find(|r| r.requester == requester) {
                        Some(r) => {
                            r.name = row.name;
                            r.person = row.person;
                        }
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
        let cert = lock(&self.identity).cert.clone();
        write_frame(&mut send, &JoinRequest { name, cert }).await?;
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

impl Inner {
    // -----------------------------------------------------------------------------------
    // Images

    fn blob_path(&self, hash: &BlobHash) -> PathBuf {
        self.blob_dir.join(to_hex(hash))
    }

    fn write_blob(&self, hash: &BlobHash, data: &[u8]) -> Result<()> {
        let path = self.blob_path(hash);
        if !path.exists() {
            // Written under another name first, so a crash cannot leave half an image behind.
            let tmp = self.blob_dir.join(format!("{}.part", to_hex(hash)));
            std::fs::write(&tmp, data)?;
            std::fs::rename(&tmp, &path)?;
        }
        Ok(())
    }

    /// Marks an image as present and tells the UI, for every room that shows it.
    fn blob_arrived(&self, hash: &BlobHash) -> Result<()> {
        let rooms = lock(&self.store).set_blob_have(hash)?;
        for room in rooms {
            let _ = self.ui.send(UiEvent::Image {
                room_id: room.to_string(),
                hash: to_hex(hash),
            });
        }
        Ok(())
    }

    /// Fetches the images the room's log mentions that we do not have, from whoever is
    /// connected. Woken by a new image or a new connection, and tries again now and then.
    async fn blob_loop(self: Arc<Self>, room: Arc<Room>) {
        loop {
            let missing = lock(&self.store)
                .missing_blobs(&room.id)
                .unwrap_or_default();
            // Peers that did not answer this round. Version 0.1 never does.
            let mut deaf: HashSet<PublicKey> = HashSet::new();
            for (hash, size) in missing {
                let mut got = self.blob_path(&hash).exists();
                let peers: Vec<(PublicKey, Connection)> = lock(&room.peers)
                    .iter()
                    .map(|(id, p)| (*id, p.conn.clone()))
                    .collect();
                for (id, conn) in peers {
                    if got {
                        break;
                    }
                    if deaf.contains(&id) {
                        continue;
                    }
                    match self.fetch_blob(&conn, &hash, size).await {
                        Ok(found) => got = found,
                        Err(err) => {
                            debug!(peer = %id.fmt_short(), "could not fetch image: {err:#}");
                            deaf.insert(id);
                        }
                    }
                }
                if got {
                    if let Err(err) = self.blob_arrived(&hash) {
                        warn!("failed to record image: {err:#}");
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(BLOB_RETRY) => {}
                _ = room.blob_poke.notified() => {}
            }
        }
    }

    /// Asks one peer for an image. `Ok(false)` if they do not have it either.
    async fn fetch_blob(&self, conn: &Connection, hash: &BlobHash, size: u32) -> Result<bool> {
        let (mut send, mut recv) = conn.open_bi().await?;
        let reply = timeout(HANDSHAKE_TIMEOUT, async {
            write_frame(&mut send, &BlobRequest { hash: *hash }).await?;
            let _ = send.finish();
            read_frame::<BlobReply>(&mut recv).await
        })
        .await
        .context("no answer")??;
        let BlobReply::Found { size: theirs } = reply else {
            return Ok(false);
        };
        ensure!(theirs == size as u64, "image is not the size it was announced as");
        let data = timeout(BLOB_TIMEOUT, recv.read_to_end(MAX_IMAGE_BYTES))
            .await
            .context("timed out")??;
        ensure!(
            data.len() == size as usize && blake3::hash(&data).as_bytes() == hash,
            "image does not match its hash"
        );
        self.write_blob(hash, &data)?;
        Ok(true)
    }

    /// Answers a request for an image, if it is one this room refers to.
    async fn serve_blob(&self, room: &Room, mut send: SendStream, mut recv: RecvStream) -> Result<()> {
        let req: BlobRequest = timeout(HANDSHAKE_TIMEOUT, read_frame(&mut recv))
            .await
            .context("timed out")??;
        let have = lock(&self.store)
            .blob_ref(&room.id, &req.hash)?
            .is_some_and(|(_, have)| have);
        let data = match have {
            true => tokio::fs::read(self.blob_path(&req.hash)).await.ok(),
            false => None,
        };
        match data {
            Some(data) => {
                let size = data.len() as u64;
                write_frame(&mut send, &BlobReply::Found { size }).await?;
                timeout(BLOB_TIMEOUT, send.write_all(&data))
                    .await
                    .context("timed out")??;
            }
            None => write_frame(&mut send, &BlobReply::Missing).await?,
        }
        send.finish()?;
        // Until the other end has it all: dropping the stream first would cut it short.
        let _ = timeout(BLOB_TIMEOUT, send.stopped()).await;
        Ok(())
    }

    // -----------------------------------------------------------------------------------
    // One person, several devices

    fn profile_state(&self) -> ProfileState {
        let mut devices: Vec<PublicKey> = lock(&self.known_siblings).iter().copied().collect();
        devices.push(self.me);
        ProfileState {
            name: lock(&self.name)
                .clone()
                .map(|name| (name, self.name_ts.load(Ordering::Relaxed))),
            rooms: lock(&self.store).profile_rooms().unwrap_or_default(),
            devices,
        }
    }

    /// Tells the person's other devices how things stand here.
    fn broadcast_profile(&self) {
        let siblings = lock(&self.siblings);
        if siblings.is_empty() {
            return;
        }
        let state = self.profile_state();
        for sibling in siblings.values() {
            let _ = sibling.tx.send(LinkMsg::State(state.clone()));
        }
    }

    /// Remembers another device of this person. True if it was new.
    fn learn_sibling(&self, device: PublicKey) -> bool {
        if device == self.me {
            return false;
        }
        {
            let mut known = lock(&self.known_siblings);
            if known.len() >= MAX_SIBLINGS || !known.insert(device) {
                return false;
            }
        }
        if let Err(err) = lock(&self.store).add_sibling(&device) {
            warn!("failed to save linked device: {err:#}");
        }
        let _ = self.ui.send(UiEvent::Profile { me: self.profile() });
        self.profile_poke.notify_one();
        true
    }

    /// Keeps a connection to each of the person's other devices that can be reached.
    async fn profile_loop(self: Arc<Self>) {
        loop {
            let mut targets = lock(&self.known_siblings).clone();
            for id in lock(&self.siblings).keys() {
                targets.remove(id);
            }
            let now = Instant::now();
            for target in targets {
                let ready = lock(&self.sibling_backoff)
                    .get(&target)
                    .is_none_or(|(_, at)| *at <= now);
                if !ready || !lock(&self.sibling_dialing).insert(target) {
                    continue;
                }
                let inner = self.clone();
                tokio::spawn(async move {
                    let res = inner.dial_sibling(target).await;
                    lock(&inner.sibling_dialing).remove(&target);
                    let mut backoff = lock(&inner.sibling_backoff);
                    match res {
                        // It was connected for a while: start afresh.
                        Ok(()) => {
                            backoff.remove(&target);
                        }
                        Err(err) => {
                            debug!(peer = %target.fmt_short(), "could not reach own device: {err:#}");
                            let entry = backoff.entry(target).or_insert((0, Instant::now()));
                            entry.0 = (entry.0 + 1).min(4);
                            entry.1 = Instant::now() + Duration::from_secs(4 << entry.0);
                        }
                    }
                    inner.profile_poke.notify_one();
                });
            }
            tokio::select! {
                _ = tokio::time::sleep(DIAL_TICK) => {}
                _ = self.profile_poke.notified() => {
                    // Not in a spin, should something keep poking.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    /// Whether the other end of a connection is a device of the same person as this one.
    fn check_sibling(&self, peer: &PublicKey, hello: &LinkMsg) -> Result<()> {
        let LinkMsg::Hello { cert } = hello else {
            bail!("expected hello");
        };
        let person = self.person();
        if *peer == person {
            return Ok(());
        }
        let cert = cert.as_ref().context("no device certificate")?;
        cert.verify(peer)?;
        ensure!(cert.person == person, "a device of someone else");
        Ok(())
    }

    async fn dial_sibling(self: &Arc<Self>, peer: PublicKey) -> Result<()> {
        let conn = timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, ALPN_LINK))
            .await
            .context("timed out")??;
        let cert = lock(&self.identity).cert.clone();
        let (send, recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &LinkMsg::Hello { cert }).await?;
            let hello: LinkMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")??;
        if let Err(err) = self.check_sibling(&peer, &hello) {
            conn.close(1u32.into(), b"not mine");
            return Err(err);
        }
        self.run_sibling(conn, send, recv, peer, true).await;
        Ok(())
    }

    /// The other end of both uses of the link protocol: a new device presenting a code, or
    /// one of ours connecting to stay in step.
    async fn accept_link(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let peer = conn.remote_id();
        let (mut send, recv, first) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let first: LinkMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, first))
        })
        .await
        .context("handshake timed out")??;
        if let LinkMsg::Claim { token } = first {
            let granted = {
                let mut offer = lock(&self.link_token);
                let ok = offer.is_some_and(|(t, until)| t == token && Instant::now() < until);
                if ok {
                    // Good for one device only.
                    *offer = None;
                }
                ok
            };
            if !granted || peer == self.me {
                write_frame(&mut send, &LinkMsg::Refused).await?;
            } else {
                let profile = lock(&self.identity).profile.to_bytes();
                write_frame(&mut send, &LinkMsg::Grant { profile }).await?;
                self.learn_sibling(peer);
            }
            let _ = send.finish();
            let _ = timeout(Duration::from_secs(10), conn.closed()).await;
            return Ok(());
        }
        self.check_sibling(&peer, &first)?;
        let cert = lock(&self.identity).cert.clone();
        write_frame(&mut send, &LinkMsg::Hello { cert }).await?;
        self.run_sibling(conn, send, recv, peer, false).await;
        Ok(())
    }

    /// Runs a connection to another of this person's devices until it ends.
    async fn run_sibling(
        self: &Arc<Self>,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        peer: PublicKey,
        we_dialed: bool,
    ) {
        let conn_id = self.conn_ids.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<LinkMsg>();
        {
            // As with room members: of two simultaneous connections, both ends keep the one
            // opened by the smaller id.
            let mut siblings = lock(&self.siblings);
            if let Some(old) = siblings.get(&peer) {
                let dialer = |we: bool| if we { self.me } else { peer };
                if dialer(we_dialed) > dialer(old.we_dialed) {
                    conn.close(0u32.into(), b"duplicate");
                    return;
                }
                old.conn.close(0u32.into(), b"duplicate");
            }
            siblings.insert(
                peer,
                Sibling {
                    conn_id,
                    conn: conn.clone(),
                    tx: tx.clone(),
                    we_dialed,
                },
            );
        }
        self.learn_sibling(peer);
        lock(&self.sibling_backoff).remove(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), "own device connected");
        let _ = tx.send(LinkMsg::State(self.profile_state()));
        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if write_frame(&mut send, &msg).await.is_err() {
                    break;
                }
            }
        });
        while let Ok(LinkMsg::State(state)) = read_frame::<LinkMsg>(&mut recv).await {
            if let Err(err) = self.merge_profile(state).await {
                warn!("failed to take on changes from another device: {err:#}");
            }
        }
        writer.abort();
        conn.close(0u32.into(), b"bye");
        let mut siblings = lock(&self.siblings);
        if siblings.get(&peer).is_some_and(|s| s.conn_id == conn_id) {
            siblings.remove(&peer);
        }
    }

    /// Takes on whatever another of our devices knows more recently: the name, the list of
    /// devices, and which rooms the person is in.
    async fn merge_profile(self: &Arc<Self>, theirs: ProfileState) -> Result<()> {
        let mut changed = false;
        for device in theirs.devices.into_iter().take(MAX_SIBLINGS) {
            changed |= self.learn_sibling(device);
        }
        if let Some((name, ts)) = theirs.name {
            let mine = (
                self.name_ts.load(Ordering::Relaxed),
                lock(&self.name).clone().unwrap_or_default(),
            );
            if check_name(&name).is_ok() && (ts, name.clone()) > mine {
                self.adopt_name(name, ts)?;
                changed = true;
            }
        }
        let mine: HashMap<RoomId, (u64, bool)> = lock(&self.store)
            .profile_rooms()?
            .into_iter()
            .map(|(room, joined, ts)| (room, (ts, joined)))
            .collect();
        for (id, joined, ts) in theirs.rooms.into_iter().take(1024) {
            if mine.get(&id).is_some_and(|known| *known >= (ts, joined)) {
                continue;
            }
            changed = true;
            let existing = lock(&self.rooms).get(&id).cloned();
            if !joined && existing.as_ref().is_some_and(|r| r.secret.is_some()) {
                // The room lives on this device, and leaving it elsewhere does not delete
                // it. Say so, and the other device comes back.
                lock(&self.store).put_profile_room(&id, true, ts + 1)?;
                continue;
            }
            lock(&self.store).put_profile_room(&id, joined, ts)?;
            let status = existing.map(|r| lock(&r.state).status);
            match (joined, status) {
                (true, None) => {
                    self.start_join(id).await?;
                }
                (true, Some(Status::Denied | Status::Removed)) => {
                    self.forget_room(&id).await?;
                    self.start_join(id).await?;
                }
                (false, Some(_)) => self.forget_room(&id).await?,
                _ => {}
            }
        }
        if changed {
            self.broadcast_profile();
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct LinkProto(Weak<Inner>);

impl ProtocolHandler for LinkProto {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Some(inner) = self.0.upgrade() {
            if let Err(err) = inner.accept_link(conn.clone()).await {
                debug!(peer = %conn.remote_id().fmt_short(), "refused link: {err:#}");
                conn.close(1u32.into(), b"refused");
            }
        }
        Ok(())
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
