//! The running client: one iroh endpoint for the user, one more for each room they own, and a
//! direct connection to every other online member of each room.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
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
    sync::{broadcast, mpsc, oneshot, watch, Notify, Semaphore},
    task::{AbortHandle, JoinHandle},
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
const MAX_SIBLING_HINTS: usize = 32;
/// How long another of our devices gets to do what it was asked and say so.
const RELAY_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the device a chatroom was made on has to be out of reach before another of the
/// owner's devices takes its join requests, and how often that is looked at.
const STANDBY_GRACE: Duration = Duration::from_secs(20);
const STANDBY_TICK: Duration = Duration::from_secs(5);
/// How many conflicting room events are looked into per room and run, and how often a
/// device sends its room log to another of the owner's that disagrees with it.
const MAX_CONFLICTS: usize = 256;
const ROOM_LOG_EVERY: Duration = Duration::from_secs(30);
/// A join request nobody answered is dropped after a week.
const JOIN_REQUEST_TTL: u64 = 7 * 24 * 60 * 60 * 1000;
/// Join requests kept open, waiting for the owner, per room and per requester.
const MAX_JOIN_WAITERS: usize = 64;
const MAX_JOIN_WAITERS_EACH: usize = 2;
/// Connections that have not yet shown who they are: in all, and from one endpoint.
const MAX_HANDSHAKES: usize = 64;
const MAX_HANDSHAKES_EACH: usize = 4;
/// The most event bytes put in one frame. Well under `MAX_FRAME`, whatever the events are.
const BATCH_BYTES: usize = 256 * 1024;
/// New events waiting to be written to one peer. One that falls this far behind is
/// disconnected, and catches up from the log when it is back.
const PEER_QUEUE: usize = 512;
/// How long a passed-on voice note counts for. They are repeated every `DIAL_TICK`.
const PRESENCE_TTL: Duration = Duration::from_secs(20);
const PRESENCE_MIN_GAP: Duration = Duration::from_millis(900);
/// With data saver on, a chatroom that is not being looked at stays connected this long
/// after it was, and otherwise checks in briefly every so often.
const DOZE_LINGER: Duration = Duration::from_secs(300);
const DOZE_WAKE_EVERY: Duration = Duration::from_secs(900);
const DOZE_WAKE_FOR: Duration = Duration::from_secs(45);
/// The largest Opus frame there is.
const MAX_VOICE_FRAME: usize = 1275;
/// A connection this new is not dropped to make room for another.
const PEER_MIN_AGE: Duration = Duration::from_secs(10);

pub struct Config {
    pub data_dir: PathBuf,
    pub net: NetMode,
    /// Whether data saver starts switched on, for a device that has not chosen. True on
    /// phones.
    pub data_saver: bool,
    /// The password, if one has been set on this data (`locked`).
    pub password: Option<String>,
}

/// Whether the data in `data_dir` has a password, which `Config.password` then has to give.
pub fn locked(data_dir: &std::path::Path) -> Result<bool> {
    std::fs::create_dir_all(data_dir)?;
    Store::open(&data_dir.join("tincan.db"))?.has_password()
}

/// A budget that refills at a steady rate, up to a ceiling.
struct Bucket {
    tokens: f64,
    cap: f64,
    rate: f64,
    last: Instant,
}

impl Bucket {
    fn new(cap: f64, per_second: f64) -> Self {
        Self {
            tokens: cap,
            cap,
            rate: per_second,
            last: Instant::now(),
        }
    }

    fn refill(&mut self) {
        let now = Instant::now();
        let gained = now.duration_since(self.last).as_secs_f64() * self.rate;
        self.tokens = (self.tokens + gained).min(self.cap);
        self.last = now;
    }

    /// Takes `n` if there is that much.
    fn try_take(&mut self, n: f64) -> bool {
        self.refill();
        if self.tokens < n {
            return false;
        }
        self.tokens -= n;
        true
    }

    /// Takes `n` whether it is there or not, and says how long to hold off for the budget
    /// to be back in credit.
    fn take(&mut self, n: f64) -> Duration {
        self.refill();
        self.tokens -= n;
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((-self.tokens / self.rate).min(3600.0))
        }
    }
}

/// Connections being accepted that have not got as far as saying who they are.
#[derive(Default)]
struct Handshakes {
    total: usize,
    each: HashMap<PublicKey, usize>,
}

struct HandshakeGuard {
    all: Arc<Mutex<Handshakes>>,
    peer: PublicKey,
}

impl Drop for HandshakeGuard {
    fn drop(&mut self) {
        let mut all = lock(&self.all);
        all.total = all.total.saturating_sub(1);
        if let Some(n) = all.each.get_mut(&self.peer) {
            *n -= 1;
            if *n == 0 {
                all.each.remove(&self.peer);
            }
        }
    }
}

#[derive(Clone)]
pub enum NetMode {
    /// The public iroh network: n0's address lookup and relays, with hole punching.
    Default,
    /// No relays and no outside lookups: endpoints find each other through the shared table
    /// on loopback. For tests.
    Local(MemoryLookup),
}

/// One encoded picture of a screen being shown: ours on its way out, or one we are watching.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// Can be decoded without the frames before it.
    pub key: bool,
    /// When it was captured, in microseconds on the sender's own clock.
    pub ts: u64,
    pub data: Bytes,
}

/// What the device showing its screen needs to know about those watching.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StreamDemand {
    /// How many are watching. With nobody there is nothing to capture or encode.
    pub viewers: usize,
    /// Goes up whenever someone needs a frame that stands on its own: they have just
    /// started watching, or fell behind and had frames dropped.
    pub key: u64,
}

/// Someone watching our screen.
struct Viewer {
    conn_id: u64,
    queue: Arc<ViewerQueue>,
    /// Nothing is of use to them before the next key frame.
    need_key: bool,
}

/// Frames on their way to one viewer. Emptied from the sending side when they fall behind,
/// which a channel could not do.
#[derive(Default)]
struct ViewerQueue {
    frames: Mutex<VecDeque<VideoFrame>>,
    wake: Notify,
    closed: AtomicBool,
}

impl ViewerQueue {
    /// The next frame, or `None` once we have stopped sending to them.
    async fn next(&self) -> Option<VideoFrame> {
        loop {
            let waiting = self.wake.notified();
            if let Some(frame) = lock(&self.frames).pop_front() {
                return Some(frame);
            }
            if self.closed.load(Ordering::Relaxed) {
                return None;
            }
            waiting.await;
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.queue.closed.store(true, Ordering::Relaxed);
        self.queue.wake.notify_one();
    }
}

/// Frames waiting to be written to one viewer: about a second. One who falls further
/// behind than that skips ahead to the next key frame.
const VIEWER_QUEUE: usize = 60;
/// How long one frame may take to reach a viewer before they are given up on.
const VIDEO_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// An opus frame from someone in our voice channel.
#[derive(Debug, Clone)]
pub struct VoicePacket {
    pub peer: PublicKey,
    pub seq: u32,
    pub data: Bytes,
    /// How loud the person has set this speaker: 1.0 unless changed.
    pub gain: f32,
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
    /// Devices a room says are this person's. Worth dialing, but a room's owner can say
    /// anything: they count as ours only once they have shown a certificate.
    sibling_hints: Mutex<HashSet<PublicKey>>,
    siblings: Mutex<HashMap<PublicKey, Sibling>>,
    sibling_dialing: Mutex<HashSet<PublicKey>>,
    sibling_backoff: Mutex<HashMap<PublicKey, (u32, Instant)>>,
    profile_poke: Notify,
    /// The code currently on offer to a new device, and when it lapses.
    link_token: Mutex<Option<([u8; 16], Instant)>>,
    /// Owner actions handed to another of our devices and not answered yet.
    relays: Mutex<HashMap<u64, oneshot::Sender<Option<String>>>>,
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
    /// Who is watching our screen, by device.
    viewers: Mutex<HashMap<PublicKey, Viewer>>,
    demand: watch::Sender<StreamDemand>,
    conn_ids: AtomicU64,
    settings: Mutex<Settings>,
    /// From the settings, in the form the hot paths want: who is ignored, and how loud
    /// everyone else is where that is not the usual.
    ignored: Mutex<HashSet<PublicKey>>,
    volumes: Mutex<HashMap<PublicKey, f32>>,
    /// The chatroom the person is looking at, as far as the interface has said.
    focus: Mutex<Option<RoomId>>,
    /// What this device may post, and how often it may change its name.
    send_limit: Mutex<Bucket>,
    rename_limit: Mutex<Bucket>,
    /// Image bytes fetched unasked for each person, against their daily allowance.
    image_budget: Mutex<HashMap<PublicKey, Bucket>>,
    handshakes: Arc<Mutex<Handshakes>>,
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
    /// Whether it has shown that it knows `LinkMsg::Do`, and the chatrooms it holds the
    /// key of. Both from its last `State`.
    modern: bool,
    keys: HashSet<RoomId>,
    /// The chatrooms it is taking join requests for in place of the device they were made on.
    hosting: HashSet<RoomId>,
}

/// Where an owner's action gets signed.
enum Route {
    Here,
    Via(PublicKey),
}

#[derive(Default)]
struct MyVoice {
    at: Option<(RoomId, ChannelId)>,
    muted: bool,
    seq: u32,
    /// What we are showing of our screen to the channel: its title.
    stream: Option<String>,
}

struct Room {
    id: RoomId,
    /// Present only on the device the room was made on, which is also the one that takes
    /// its join requests.
    secret: Option<SecretKey>,
    /// The same key, handed over by another device of the owner.
    key_copy: OnceLock<SecretKey>,
    /// Join requests waiting on the owner's other devices, as each last described them.
    remote_requests: Mutex<HashMap<PublicKey, Vec<JoinAsk>>>,
    /// On the device the room was made on: another device took its join requests for a
    /// while, so the room's address may be pointing there.
    stood_in: AtomicBool,
    /// Room events seen that differ from the one held under the same number.
    conflicts_seen: Mutex<HashSet<[u8; 64]>>,
    /// Pairs of such events whose contents still have to be said again (`OwnerCmd::Heal`).
    /// Kept on disk too (`heal:<room>`), until an owner's device has done it.
    heals: Mutex<Vec<(SignedEvent, SignedEvent)>>,
    /// Serialises the saying again, so that it is not done twice.
    healing: Mutex<()>,
    /// How many room-key events there are and a digest of them, while that is known.
    digest: Mutex<Option<(u64, [u8; 32])>>,
    /// When the room log was last sent to each of the owner's other devices.
    log_sent: Mutex<HashMap<PublicKey, Instant>>,
    state: Mutex<RoomState>,
    peers: Mutex<HashMap<PublicKey, Peer>>,
    dialing: Mutex<HashSet<PublicKey>>,
    dial_backoff: Mutex<HashMap<PublicKey, (u32, Instant)>>,
    /// Open join requests still connected and waiting for the owner's decision.
    waiters: Mutex<HashMap<PublicKey, Vec<mpsc::UnboundedSender<JoinReply>>>>,
    tasks: Mutex<Vec<AbortHandle>>,
    /// The room's own endpoint, which takes join requests: on the device the room was made
    /// on, or on another of the owner's while that one cannot be reached.
    router: Mutex<Option<Router>>,
    poke: Notify,
    /// Wakes the task that fetches missing images.
    blob_poke: Notify,
    /// Serialises local writes so two of them cannot take the same sequence number.
    append: Mutex<()>,
    /// Voice presence heard through other members rather than from the device itself.
    voice_seen: Mutex<HashMap<PublicKey, Seen>>,
    /// Data saver: connected until then even if not being looked at, and when it last was.
    awake_until: Mutex<Instant>,
    last_awake: Mutex<Option<Instant>>,
    /// The replaceable part of the invite code: for the owner the one a joiner must show,
    /// for anyone else the one they came in with.
    invite: Mutex<Option<InviteToken>>,
    /// Owner only: whether strangers may ask to join, and who has been told no.
    accepting: AtomicBool,
    declined: Mutex<HashSet<PublicKey>>,
}

impl Room {
    /// The room key, if this device has it by either route.
    fn signing_key(&self) -> Option<&SecretKey> {
        self.secret.as_ref().or_else(|| self.key_copy.get())
    }

    /// Everyone waiting to be let in: who asked this device, then who asked the owner's
    /// others.
    fn waiting(&self, st: &RoomState) -> Vec<JoinAsk> {
        let mut all: Vec<JoinAsk> = st.join_requests.iter().map(ask).collect();
        let remote = lock(&self.remote_requests);
        let mut devices: Vec<_> = remote.keys().collect();
        devices.sort();
        for device in devices {
            for r in &remote[device] {
                if !all.iter().any(|known| known.requester == r.requester) {
                    all.push(r.clone());
                }
            }
        }
        all
    }
}

struct Seen {
    channel: Option<ChannelId>,
    muted: bool,
    stamp: u64,
    at: Instant,
}

impl Seen {
    /// The channel, unless the note has gone unrepeated for too long.
    fn live(&self) -> Option<ChannelId> {
        self.channel.filter(|_| self.at.elapsed() < PRESENCE_TTL)
    }
}

struct Peer {
    conn_id: u64,
    conn: Connection,
    tx: mpsc::Sender<PeerMsg>,
    we_dialed: bool,
    voice: Option<ChannelId>,
    muted: bool,
    /// What it says it is showing of its screen.
    stream: Option<String>,
    /// Voice frames taken from this peer: a little over the 50 a second there should be.
    voice_rate: Bucket,
    since: Instant,
}

impl Peer {
    /// Queues a message. A peer that is not keeping up is dropped rather than buffered for
    /// without limit: it gets what it missed from the log when it reconnects.
    fn send(&self, msg: PeerMsg) {
        if self.tx.try_send(msg).is_err() {
            self.conn.close(2u32.into(), b"too slow");
        }
    }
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

/// The ignored people and the changed volumes of the settings, as keys.
fn settings_index(settings: &Settings) -> (HashSet<PublicKey>, HashMap<PublicKey, f32>) {
    let ignored = settings.ignored.iter().filter_map(|id| id.parse().ok()).collect();
    let volumes = settings
        .volumes
        .iter()
        .filter_map(|(id, v)| Some((id.parse().ok()?, *v as f32 / 100.0)))
        .collect();
    (ignored, volumes)
}

fn ask(row: &JoinRequestRow) -> JoinAsk {
    JoinAsk {
        requester: row.requester,
        person: row.person,
        name: row.name.clone(),
        ts: row.ts,
    }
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
        let mut store = Store::open(&config.data_dir.join("tincan.db"))?;
        if store.has_password()? {
            let password = config.password.as_deref().context("the password is needed")?;
            store.unlock(password)?;
        }
        let secret = match store.secret_get("secret")? {
            Some(bytes) => SecretKey::from_bytes(&bytes),
            None => {
                let key = SecretKey::generate();
                store.secret_set("secret", &key.to_bytes())?;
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
        let profile = match store.secret_get("profile")? {
            Some(bytes) => SecretKey::from_bytes(&bytes),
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
        let mut settings: Settings = match store.kv_get("settings")? {
            Some(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            None => Settings {
                data_saver: config.data_saver,
                ..Settings::default()
            },
        };
        settings.tidy();
        let (ignored, volumes) = settings_index(&settings);

        let endpoint = bind_endpoint(&config.net, secret.clone()).await?;
        let (ui, _) = broadcast::channel(1024);
        let (voice_tx, voice_rx) = mpsc::channel(256);
        let inner = Arc::new(Inner {
            me: secret.public(),
            identity: Mutex::new(Identity::new(profile, secret.public())),
            blob_dir,
            name_ts: AtomicU64::new(name_ts),
            known_siblings: Mutex::new(known_siblings),
            sibling_hints: Mutex::new(HashSet::new()),
            siblings: Mutex::new(HashMap::new()),
            sibling_dialing: Mutex::new(HashSet::new()),
            sibling_backoff: Mutex::new(HashMap::new()),
            profile_poke: Notify::new(),
            link_token: Mutex::new(None),
            relays: Mutex::new(HashMap::new()),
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
            viewers: Mutex::new(HashMap::new()),
            demand: watch::channel(StreamDemand::default()).0,
            conn_ids: AtomicU64::new(1),
            settings: Mutex::new(settings),
            ignored: Mutex::new(ignored),
            volumes: Mutex::new(volumes),
            focus: Mutex::new(None),
            send_limit: Mutex::new(Bucket::new(10.0, 1.0)),
            rename_limit: Mutex::new(Bucket::new(3.0, 1.0 / 20.0)),
            image_budget: Mutex::new(HashMap::new()),
            handshakes: Arc::default(),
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
        let task = tokio::spawn(inner.clone().standby_loop());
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
        views.sort_by_key(|a| a.name.to_lowercase());
        StateView {
            me: self.0.profile(),
            rooms: views,
            voice: self.0.my_voice_view(),
            settings: self.settings(),
        }
    }

    pub fn settings(&self) -> Settings {
        lock(&self.0.settings).clone()
    }

    /// Changes the settings named in `patch`, a JSON object with some of the fields of
    /// `Settings`, and returns them all.
    pub fn set_settings(&self, patch: serde_json::Value) -> Result<Settings> {
        let inner = &self.0;
        let me = inner.person().to_string();
        let (old, new) = {
            let mut current = lock(&inner.settings);
            let mut value = serde_json::to_value(&*current)?;
            let (Some(into), Some(from)) = (value.as_object_mut(), patch.as_object()) else {
                bail!("settings must be an object");
            };
            for (k, v) in from {
                ensure!(into.contains_key(k), "unknown setting: {k}");
                into.insert(k.clone(), v.clone());
            }
            let mut new: Settings = serde_json::from_value(value).context("bad settings")?;
            new.tidy();
            new.ignored.retain(|id| *id != me);
            let old = std::mem::replace(&mut *current, new.clone());
            (old, new)
        };
        lock(&inner.store).kv_set("settings", &serde_json::to_vec(&new)?)?;
        let (ignored, volumes) = settings_index(&new);
        *lock(&inner.ignored) = ignored;
        *lock(&inner.volumes) = volumes;
        let _ = inner.ui.send(UiEvent::Settings {
            settings: new.clone(),
        });
        if old.data_saver != new.data_saver {
            // Allowances were sized for the other mode.
            lock(&inner.image_budget).clear();
        }
        if old.data_saver != new.data_saver || old.ignored != new.ignored {
            let rooms: Vec<_> = lock(&inner.rooms).values().cloned().collect();
            for room in rooms {
                // Someone no longer ignored has things for us to catch up on.
                let heads = inner.have_heads(&room);
                for peer in lock(&room.peers).values() {
                    peer.send(PeerMsg::Have {
                        heads: heads.clone(),
                    });
                }
                room.poke.notify_one();
            }
        }
        if old.image_cache_mb != new.image_cache_mb || old.data_saver != new.data_saver {
            inner.trim_cache();
        }
        Ok(new)
    }

    /// Says which chatroom the person is looking at, if any. With data saver on, that is
    /// the one that stays connected.
    pub fn set_focus(&self, room: Option<&str>) {
        let inner = &self.0;
        let id: Option<RoomId> = room.and_then(|r| r.parse().ok());
        let old = std::mem::replace(&mut *lock(&inner.focus), id);
        if old == id {
            return;
        }
        let rooms = lock(&inner.rooms);
        if let Some(room) = old.and_then(|id| rooms.get(&id)) {
            *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
        }
        if let Some(room) = id.and_then(|id| rooms.get(&id)) {
            room.poke.notify_one();
        }
    }

    pub fn set_name(&self, name: &str) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        if lock(&self.0.name).as_deref() == Some(name.as_str()) {
            return Ok(());
        }
        ensure!(
            lock(&self.0.rename_limit).try_take(1.0),
            "you have changed your name several times just now. Try again in a minute"
        );
        let ts = now_ms().max(self.0.name_ts.load(Ordering::Relaxed) + 1);
        self.0.adopt_name(name, ts)?;
        self.0.broadcast_profile();
        Ok(())
    }

    pub fn has_password(&self) -> bool {
        lock(&self.0.store).has_password().unwrap_or(false)
    }

    /// Sets, changes or removes the password that this device's keys are stored under and
    /// that Tincan asks for when it starts. `current` has to be right if there is one.
    pub fn set_password(&self, current: Option<&str>, new: Option<&str>) -> Result<()> {
        let mut store = lock(&self.0.store);
        if store.has_password()? {
            store.unlock(current.unwrap_or_default())?;
        }
        store.set_password(new.filter(|p| !p.is_empty()))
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
        // The room's ID, and after it the part of the code its owner can replace, if any.
        let code = code.trim().to_ascii_lowercase();
        let parsed = (code.is_ascii() && matches!(code.len(), 64 | 80))
            .then(|| {
                let id = code[..64].parse::<RoomId>().ok()?;
                let token = match code.len() {
                    64 => None,
                    _ => Some(from_hex::<8>(&code[64..])?),
                };
                Some((id, token))
            })
            .flatten();
        let (id, token) = parsed.context("that is not a valid invite code")?;
        ensure!(id != inner.me, "that is your own ID, not a chatroom invite");
        let existing = lock(&inner.rooms).get(&id).cloned();
        if let Some(room) = existing {
            let status = lock(&room.state).status;
            match status {
                Status::Joined => bail!("you are already in this chatroom"),
                Status::Pending => {
                    // Perhaps with a newer code than the one that got no answer.
                    if token.is_some() {
                        inner.set_invite(&room, token)?;
                    }
                    return Ok(inner.room_view(&room));
                }
                // Start over with a clean slate and ask again.
                Status::Denied | Status::Removed => inner.forget_room(&id).await?,
            }
        }
        lock(&inner.store).put_profile_room(&id, true, now_ms())?;
        if let Some(token) = token {
            lock(&inner.store).kv_set(&format!("invite:{id}"), &token)?;
        }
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

    pub async fn approve_join(&self, room: &str, requester: &str) -> Result<()> {
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        self.0.owner_do(room, OwnerCmd::Approve { requester }).await
    }

    pub async fn deny_join(&self, room: &str, requester: &str) -> Result<()> {
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        self.0.owner_do(room, OwnerCmd::Deny { requester }).await
    }

    /// Lets everyone who was declined ask again.
    pub fn forget_declined(&self, room: &str) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can do that");
        {
            let store = lock(&self.0.store);
            store.clear_declined(&room.id)?;
            // For the person's other devices, which keep the list too.
            store.kv_set(
                &format!("declined_cleared:{}", room.id),
                &now_ms().to_le_bytes(),
            )?;
        }
        lock(&room.declined).clear();
        self.0.emit_room(&room);
        self.0.broadcast_profile();
        Ok(())
    }

    /// Whether people who are not members yet may ask to join. Other devices of members
    /// are let in either way.
    pub fn set_accepting(&self, room: &str, accepting: bool) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can do that");
        {
            let store = lock(&self.0.store);
            let key = format!("closed:{}", room.id);
            match accepting {
                true => store.kv_delete(&key)?,
                false => store.kv_set(&key, &[1])?,
            }
        }
        room.accepting.store(accepting, Ordering::Relaxed);
        self.0.emit_room(&room);
        self.0.broadcast_profile();
        Ok(())
    }

    /// Replaces the invite code. The old one, and the bare room ID, stop letting anyone ask
    /// to join; requests already waiting stay.
    pub fn reset_invite(&self, room: &str) -> Result<RoomView> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can change the invite code");
        self.0.set_invite(&room, Some(rand::random()))?;
        self.0.emit_room(&room);
        self.0.broadcast_profile();
        Ok(self.0.room_view(&room))
    }

    /// Removes a person, which means every device of theirs. With `purge`, everything they
    /// wrote in the room is deleted too, for everyone.
    pub async fn remove_member(&self, room: &str, member: &str, purge: bool) -> Result<()> {
        let member: PublicKey = member.parse().map_err(|_| anyhow!("bad id"))?;
        self.0
            .owner_do(room, OwnerCmd::Remove { member, purge })
            .await
    }

    pub async fn create_channel(&self, room: &str, kind: ChannelKind, name: &str) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        self.0.owner_do(room, OwnerCmd::Channel { kind, name }).await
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
        self.0.may_post()?;
        self.0
            .append_own(&room, EventBody::Message { channel, text })
    }

    /// Posts a picture, with an optional caption. `width` and `height` only reserve space for
    /// it in the conversation before it has loaded. `thumb` is a small preview of it (an
    /// image itself), or empty.
    #[allow(clippy::too_many_arguments)]
    pub fn send_image(
        &self,
        room: &str,
        channel: ChannelId,
        data: &[u8],
        width: u32,
        height: u32,
        text: &str,
        thumb: &[u8],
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
        ensure!(
            image_fits(data, u32::MAX, MAX_IMAGE_PIXELS),
            "that image has too many pixels to send"
        );
        inner.may_post()?;
        let hash = *blake3::hash(data).as_bytes();
        inner.write_blob(&hash, data)?;
        let (size, width, height) = (
            data.len() as u32,
            width.clamp(1, 16384),
            height.clamp(1, 16384),
        );
        // The form with a preview is newer: version 0.2 cannot read it.
        let body = match thumb_url(thumb) {
            Some(_) => EventBody::ImageV2 {
                channel,
                hash,
                size,
                width,
                height,
                text,
                thumb: thumb.to_vec(),
            },
            None => EventBody::Image {
                channel,
                hash,
                size,
                width,
                height,
                text,
            },
        };
        inner.append_own(&room, body)?;
        inner.trim_cache();
        Ok(())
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
        // A small file can still unpack into more memory than there is.
        ensure!(
            image_fits(&data, u32::MAX, MAX_IMAGE_PIXELS),
            "this image has too many pixels to show safely"
        );
        Ok((mime, data))
    }

    /// Fetches an image that was held back for being too big, too old or one of too many.
    pub fn fetch_image(&self, room: &str, hash: &str) -> Result<()> {
        let room = self.0.room(room)?;
        let hash: BlobHash = from_hex(hash).context("bad image id")?;
        ensure!(
            lock(&self.0.store).want_blob(&room.id, &hash)?,
            "no such image"
        );
        room.blob_poke.notify_one();
        Ok(())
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
            store.secret_set("profile", &profile)?;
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
            // What was being shown was for the channel we were in.
            if previous != v.at {
                v.stream = None;
            }
            previous
        };
        if previous != Some((room.id, channel)) {
            inner.drop_viewers();
        }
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
        let previous = {
            let mut v = lock(&inner.voice);
            v.stream = None;
            v.at.take()
        };
        inner.drop_viewers();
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

    /// Starts showing our screen to the voice channel we are in, under this title. Says
    /// only that there is something to watch: frames go out with `stream_send`, to those
    /// who ask.
    pub fn stream_start(&self, title: &str) -> Result<()> {
        let inner = &self.0;
        let title: String = title
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_STREAM_TITLE)
            .collect();
        let room = {
            let mut v = lock(&inner.voice);
            let Some((room, _)) = v.at else {
                bail!("join a voice channel first");
            };
            v.stream = Some(title.trim().to_string());
            room
        };
        if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
            inner.announce_voice(&room);
        }
        inner.emit_my_voice();
        Ok(())
    }

    pub fn stream_stop(&self) {
        let inner = &self.0;
        let at = {
            let mut v = lock(&inner.voice);
            if v.stream.take().is_none() {
                return;
            }
            v.at
        };
        inner.drop_viewers();
        if let Some((room, _)) = at {
            if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
                inner.announce_voice(&room);
            }
        }
        inner.emit_my_voice();
    }

    /// How many are watching, and whether any of them needs a key frame.
    pub fn stream_demand(&self) -> watch::Receiver<StreamDemand> {
        self.0.demand.subscribe()
    }

    /// Hands one encoded frame to everyone watching.
    pub fn stream_send(&self, frame: VideoFrame) {
        let inner = &self.0;
        let mut behind = false;
        for viewer in lock(&inner.viewers).values_mut() {
            if viewer.need_key && !frame.key {
                continue;
            }
            viewer.need_key = false;
            let mut frames = lock(&viewer.queue.frames);
            if frames.len() >= VIEWER_QUEUE {
                // Too slow for this: what is waiting for them is let go, and they pick up
                // again at the next frame that stands on its own.
                frames.clear();
                viewer.need_key = !frame.key;
                behind |= viewer.need_key;
            }
            if !viewer.need_key {
                frames.push_back(frame.clone());
                viewer.queue.wake.notify_one();
            }
        }
        if behind {
            inner.demand.send_modify(|d| d.key += 1);
        }
    }

    /// Starts watching what a device in our voice channel is showing. The frames come out
    /// of the receiver, beginning with a key frame; dropping it stops watching, and it
    /// ends by itself when they stop showing or cannot be reached.
    pub async fn stream_watch(&self, room: &str, device: &str) -> Result<mpsc::Receiver<VideoFrame>> {
        let inner = &self.0;
        let room = inner.room(room)?;
        let device: PublicKey = device.parse().map_err(|_| anyhow!("bad device id"))?;
        let conn = lock(&room.peers)
            .get(&device)
            .filter(|p| p.stream.is_some())
            .map(|p| p.conn.clone())
            .context("they are not showing their screen")?;
        let (mut send, mut recv) = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            send.write_all(&(WATCH_REQUEST.len() as u32).to_le_bytes()).await?;
            send.write_all(WATCH_REQUEST).await?;
            let reply: WatchReply = read_frame(&mut recv).await?;
            match reply {
                WatchReply::Ok { codec } if codec == "h264" => anyhow::Ok((send, recv)),
                WatchReply::Ok { .. } => bail!("their stream is in a form this version cannot show"),
                WatchReply::No => bail!("their stream is not open to you: join their voice channel"),
            }
        })
        .await
        .context("they did not answer")??;
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        tokio::spawn(async move {
            let read = async {
                loop {
                    let mut head = [0u8; 13];
                    recv.read_exact(&mut head).await?;
                    let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
                    ensure!(len <= MAX_VIDEO_FRAME, "frame too large");
                    let mut data = vec![0u8; len];
                    recv.read_exact(&mut data).await?;
                    let frame = VideoFrame {
                        key: head[4] & VIDEO_KEY != 0,
                        ts: u64::from_le_bytes(head[5..13].try_into().expect("8 bytes")),
                        data: data.into(),
                    };
                    // Waits if the frames are not being taken, which the sender notices.
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                }
                anyhow::Ok(())
            };
            tokio::select! {
                _ = read => {}
                _ = tx.closed() => {}
            }
            // Tells the other end we are no longer watching.
            let _ = send.finish();
            let _ = recv.stop(0u32.into());
        });
        Ok(rx)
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

    /// Keeps this device to a pace a person could type at, so that a stuck key or a script
    /// cannot bury a room.
    fn may_post(&self) -> Result<()> {
        ensure!(
            lock(&self.send_limit).try_take(1.0),
            "you are sending messages too quickly. Wait a moment"
        );
        Ok(())
    }

    fn policy(&self) -> Policy {
        lock(&self.settings).policy()
    }

    /// Whether a room should be on the network. Always, unless data saver is on: then only
    /// while it is being looked at or talked in, or for a short while now and then.
    fn awake(&self, room: &Room) -> bool {
        if !lock(&self.settings).data_saver {
            return true;
        }
        *lock(&self.focus) == Some(room.id)
            || lock(&self.voice).at.is_some_and(|(r, _)| r == room.id)
            || Instant::now() < *lock(&room.awake_until)
    }

    fn set_invite(&self, room: &Room, token: Option<InviteToken>) -> Result<()> {
        let key = format!("invite:{}", room.id);
        match token {
            Some(token) => lock(&self.store).kv_set(&key, &token)?,
            None => lock(&self.store).kv_delete(&key)?,
        }
        *lock(&room.invite) = token;
        Ok(())
    }

    /// Devices we are not connected to that are known to be in our voice channel here.
    fn voice_mates(&self, room: &Room) -> HashSet<PublicKey> {
        let Some((_, channel)) = lock(&self.voice).at.filter(|(r, _)| *r == room.id) else {
            return HashSet::new();
        };
        lock(&room.voice_seen)
            .iter()
            .filter(|(_, seen)| seen.live() == Some(channel))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Whether one more member connection can be taken on. When there are as many as the
    /// settings allow, the one held longest is dropped for it: that peer has had time to
    /// find others, while the newcomer may know nobody but us, as someone who has just
    /// joined knows only the owner. None is dropped that is younger than `PEER_MIN_AGE`,
    /// so connections cannot be made to churn.
    fn make_room_for(&self, room: &Room, peer: &PublicKey) -> bool {
        let max = self.policy().peers_max;
        let mine = lock(&self.known_siblings).clone();
        let mates = self.voice_mates(room);
        // Never counted or dropped: our own other devices, and anyone in our voice channel.
        let keep = |id: &PublicKey| mine.contains(id) || mates.contains(id);
        let mut peers = lock(&room.peers);
        if peers.len() < max || peers.contains_key(peer) || keep(peer) {
            return true;
        }
        let oldest = peers
            .iter()
            .filter(|(id, p)| !keep(id) && p.since.elapsed() >= PEER_MIN_AGE)
            .min_by_key(|(_, p)| p.since)
            .map(|(id, _)| *id);
        match oldest.and_then(|id| peers.remove(&id)) {
            Some(old) => {
                old.conn.close(0u32.into(), b"making room");
                true
            }
            None => false,
        }
    }

    /// Counts a connection that has yet to show who it is, or refuses it if there are too
    /// many of those. Dropping the result stops the count.
    fn begin_handshake(&self, peer: PublicKey) -> Result<HandshakeGuard> {
        let mut all = lock(&self.handshakes);
        ensure!(all.total < MAX_HANDSHAKES, "too many connections starting at once");
        let each = all.each.entry(peer).or_insert(0);
        ensure!(*each < MAX_HANDSHAKES_EACH, "too many connections from this endpoint");
        *each += 1;
        all.total += 1;
        Ok(HandshakeGuard {
            all: self.handshakes.clone(),
            peer,
        })
    }

    fn my_voice_view(&self) -> Option<MyVoiceView> {
        let (at, muted, stream) = {
            let v = lock(&self.voice);
            (v.at, v.muted, v.stream.clone())
        };
        let (room, channel) = at?;
        let mut viewers: Vec<String> = Vec::new();
        if stream.is_some() {
            let watching: Vec<PublicKey> = lock(&self.viewers).keys().copied().collect();
            if let Some(room) = lock(&self.rooms).get(&room).cloned() {
                let st = lock(&room.state);
                for device in watching {
                    let person = st.person_of(&device).to_string();
                    if !viewers.contains(&person) {
                        viewers.push(person);
                    }
                }
            }
            viewers.sort();
        }
        Some(MyVoiceView {
            room: room.to_string(),
            channel,
            muted,
            stream,
            viewers,
        })
    }

    /// Stops sending our screen to everyone watching it.
    fn drop_viewers(&self) {
        lock(&self.viewers).clear();
        self.demand.send_modify(|d| d.viewers = 0);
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
                    .filter_map(|(id, p)| {
                        p.voice.map(|channel| (*id, channel, p.muted, p.stream.clone()))
                    })
                    .collect(),
            )
        };
        {
            let v = lock(&self.voice);
            if let Some((_, channel)) = v.at.filter(|(r, _)| *r == room.id) {
                in_voice.push((self.me, channel, v.muted, v.stream.clone()));
            }
        }
        // And those we only hear about through others, in a room too big for a full mesh.
        for (id, seen) in lock(&room.voice_seen).iter() {
            if let Some(channel) = seen.live() {
                if *id != self.me && !online.contains(id) {
                    in_voice.push((*id, channel, seen.muted, None));
                }
            }
        }
        in_voice.sort();
        let invite = match *lock(&room.invite) {
            Some(token) => format!("{}{}", room.id, to_hex(&token)),
            None => room.id.to_string(),
        };
        let declined = lock(&room.declined).len();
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
                None => {
                    let name = st.names.get(&m.person);
                    members.push((
                        m.person,
                        MemberView {
                            id: m.person.to_string(),
                            name: name.map_or("?", |n| n.name.as_str()).to_string(),
                            active: m.active,
                            online,
                            is_owner,
                            devices: m.active as usize,
                            was: name.and_then(|n| n.previous.clone()),
                            renamed_at: name.map_or(0, |n| n.stamp.0),
                        },
                    ))
                }
            }
        }
        RoomView {
            id: room.id.to_string(),
            invite,
            accepting: room.accepting.load(Ordering::Relaxed),
            declined,
            name: st.name.clone(),
            status: st.status.as_str().into(),
            is_owner: room.secret.is_some(),
            mine: room.secret.is_some()
                || st.owner.is_some_and(|owner| st.person_of(&owner) == person),
            channels: st.channels.clone(),
            members: members.into_iter().map(|(_, view)| view).collect(),
            join_requests: room
                .waiting(&st)
                .into_iter()
                .map(|r| JoinRequestView {
                    id: r.requester.to_string(),
                    person: r.person.to_string(),
                    name: r.name,
                    ts: r.ts,
                })
                .collect(),
            voice: in_voice
                .into_iter()
                .filter(|(id, ..)| joined && (*id == self.me || st.is_active(id)))
                .map(|(id, channel, muted, stream)| VoiceParticipant {
                    id: id.to_string(),
                    member: st.person_of(&id).to_string(),
                    channel,
                    muted,
                    stream,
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
            // Ones nobody answered in a week are let go.
            let cutoff = now_ms().saturating_sub(JOIN_REQUEST_TTL);
            for stale in st.join_requests.iter().filter(|r| r.ts < cutoff) {
                store.delete_join_request(&row.id, &stale.requester)?;
            }
            st.join_requests.retain(|r| r.ts >= cutoff);
        }
        let (invite, closed, declined, key_copy, heals) = {
            let store = lock(&self.store);
            (
                store
                    .kv_get(&format!("invite:{}", row.id))?
                    .and_then(|b| InviteToken::try_from(b).ok()),
                store.kv_get(&format!("closed:{}", row.id))?.is_some(),
                store.declined(&row.id)?,
                store
                    .secret_get(&format!("roomkey:{}", row.id))?
                    .map(|b| SecretKey::from_bytes(&b))
                    .filter(|key| key.public() == row.id && row.secret.is_none()),
                store
                    .kv_get(&format!("heal:{}", row.id))?
                    .and_then(|b| postcard::from_bytes(&b).ok())
                    .unwrap_or_default(),
            )
        };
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
            key_copy: key_copy.map(OnceLock::from).unwrap_or_default(),
            remote_requests: Mutex::new(HashMap::new()),
            stood_in: AtomicBool::new(false),
            conflicts_seen: Mutex::new(HashSet::new()),
            heals: Mutex::new(heals),
            healing: Mutex::new(()),
            digest: Mutex::new(None),
            log_sent: Mutex::new(HashMap::new()),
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
            voice_seen: Mutex::new(HashMap::new()),
            awake_until: Mutex::new(Instant::now()),
            last_awake: Mutex::new(None),
            invite: Mutex::new(invite),
            accepting: AtomicBool::new(!closed),
            declined: Mutex::new(declined.into_iter().collect()),
        });
        lock(&self.rooms).insert(room.id, room.clone());
        // A room is one of the places a device finds the person's other devices.
        let person = self.person();
        for device in lock(&room.state).devices_of(&person) {
            self.hint_sibling(device);
        }

        if room.secret.is_some() {
            self.host_joins(&room).await?;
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

    /// Opens the room's own endpoint, where people ask to join.
    async fn host_joins(self: &Arc<Self>, room: &Arc<Room>) -> Result<()> {
        let key = room.signing_key().context("not the owner")?;
        let endpoint = bind_endpoint(&self.net, key.clone()).await?;
        let router = Router::builder(endpoint)
            .accept(
                ALPN_JOIN,
                JoinProto {
                    inner: Arc::downgrade(self),
                    room: Arc::downgrade(room),
                },
            )
            .spawn();
        let old = lock(&room.router).replace(router);
        if let Some(old) = old {
            let _ = old.shutdown().await;
        }
        Ok(())
    }

    /// Whether this device should be taking a room's join requests although the room was
    /// not made on it: when it has the key and can see none of the owner's devices that is
    /// better placed, by the same order as for signing (`owner_route`).
    fn should_stand_in(&self, room: &Room) -> bool {
        let made_on = {
            let st = lock(&room.state);
            if st.status != Status::Joined || !st.is_active(&self.me) {
                return false;
            }
            st.owner
        };
        // Data saver: a room's address is kept up only while the room is.
        self.awake(room)
            && !lock(&self.siblings).iter().any(|(id, s)| {
                s.modern
                    && (Some(*id) == made_on || s.keys.contains(&room.id) && *id < self.me)
            })
    }

    /// Hands the taking of join requests between the owner's devices as they come and go.
    async fn standby_loop(self: Arc<Self>) {
        // Nothing to wait out between test clients on loopback.
        let grace = match self.net {
            NetMode::Local(_) => Duration::from_secs(1),
            NetMode::Default => STANDBY_GRACE,
        };
        let mut since: HashMap<RoomId, Instant> = HashMap::new();
        loop {
            tokio::time::sleep(STANDBY_TICK.min(grace)).await;
            let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
            since.retain(|id, _| rooms.iter().any(|r| r.id == *id));
            for room in rooms {
                if room.signing_key().is_some() && !lock(&room.heals).is_empty() {
                    self.run_heals(&room).await;
                }
                if room.secret.is_some() {
                    // Ours again once nobody is standing in. Opened afresh, because the
                    // room's address was last announced by the device that was.
                    let away = lock(&self.siblings)
                        .values()
                        .any(|s| s.hosting.contains(&room.id));
                    if !away && room.stood_in.swap(false, Ordering::Relaxed) {
                        if let Err(err) = self.host_joins(&room).await {
                            warn!("could not reopen a chatroom to requests: {err:#}");
                        }
                    }
                    continue;
                }
                if room.key_copy.get().is_none() {
                    continue;
                }
                let hosting = lock(&room.router).is_some();
                if !self.should_stand_in(&room) {
                    since.remove(&room.id);
                    let router = lock(&room.router).take();
                    if let Some(router) = router {
                        let _ = router.shutdown().await;
                        self.broadcast_profile();
                    }
                } else if !hosting
                    && since.entry(room.id).or_insert_with(Instant::now).elapsed() >= grace
                {
                    match self.host_joins(&room).await {
                        Ok(()) => self.broadcast_profile(),
                        Err(err) => debug!("could not stand in for a chatroom: {err:#}"),
                    }
                }
            }
        }
    }

    fn start_dialing(self: &Arc<Self>, room: &Arc<Room>) {
        // For a device admitted before certificates were posted.
        self.publish_cert(room);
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

    /// Posts this device's certificate to a room that only has the owner's word for whose
    /// device it is.
    fn publish_cert(self: &Arc<Self>, room: &Arc<Room>) {
        if let Some(cert) = self.owed_cert(room) {
            if let Err(err) = self.append_own(room, EventBody::Cert { cert }) {
                debug!("could not post the device certificate yet: {err:#}");
            }
        }
    }

    /// The certificate this device still has to post in a room, if any.
    fn owed_cert(&self, room: &Room) -> Option<DeviceCert> {
        let cert = lock(&self.identity).cert.clone()?;
        let st = lock(&room.state);
        st.member(&self.me)
            .is_some_and(|m| m.active && !m.proven && m.person == cert.person)
            .then_some(cert)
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
                v.stream = None;
                true
            } else {
                false
            }
        };
        if was_here {
            self.drop_viewers();
            self.emit_my_voice();
        }
    }

    // -----------------------------------------------------------------------------------
    // What the owner does, from any of the owner's devices

    /// Carries out an owner's action: here, or by asking another of this person's devices.
    async fn owner_do(self: &Arc<Self>, room: &str, cmd: OwnerCmd) -> Result<()> {
        let room = self.room(room)?;
        match self.owner_route(&room)? {
            Route::Here => self.owner_local(&room, cmd),
            Route::Via(device) => self.relay(device, room.id, cmd).await,
        }
    }

    /// Which device signs. Room events are numbered in one sequence, so two devices that
    /// each signed the next one would leave the members with different rooms. Whenever the
    /// owner's devices can reach each other they therefore agree on one: the device the
    /// room was made on, or failing that the smallest ID among those holding the key. A
    /// device signs with its copy of the key only when it can see nobody better placed.
    fn owner_route(&self, room: &Room) -> Result<Route> {
        if room.secret.is_some() {
            return Ok(Route::Here);
        }
        let made_on = {
            let st = lock(&room.state);
            st.owner.filter(|owner| st.person_of(owner) == self.person())
        };
        let made_on = made_on.context("only the owner can do that")?;
        let siblings = lock(&self.siblings);
        if siblings.get(&made_on).is_some_and(|s| s.modern) {
            return Ok(Route::Via(made_on));
        }
        let holder = siblings
            .iter()
            .filter(|(_, s)| s.modern && s.keys.contains(&room.id))
            .map(|(id, _)| *id)
            .chain(room.key_copy.get().map(|_| self.me))
            .min();
        match holder {
            Some(id) if id == self.me => Ok(Route::Here),
            Some(id) => Ok(Route::Via(id)),
            None => bail!(
                "this device has not been given the chatroom's key yet. Open Tincan on the \
                 device the chatroom was made on while this one is running"
            ),
        }
    }

    /// Asks another of this person's devices to carry out an owner's action, and waits to
    /// hear how it went.
    async fn relay(&self, to: PublicKey, room: RoomId, cmd: OwnerCmd) -> Result<()> {
        let id: u64 = rand::random();
        let (tx, rx) = oneshot::channel();
        lock(&self.relays).insert(id, tx);
        let sent = lock(&self.siblings)
            .get(&to)
            .is_some_and(|s| s.tx.send(LinkMsg::Do { id, room, cmd }).is_ok());
        let answer = match sent {
            true => timeout(RELAY_TIMEOUT, rx).await.ok().and_then(|r| r.ok()),
            false => None,
        };
        lock(&self.relays).remove(&id);
        match answer {
            Some(None) => Ok(()),
            Some(Some(error)) => bail!("{error}"),
            // Not done here instead: it may have been done there.
            None => bail!("your other device did not answer. Try again in a moment"),
        }
    }

    /// Carries out an owner's action on this device, which has to hold the room key.
    fn owner_local(self: &Arc<Self>, room: &Arc<Room>, cmd: OwnerCmd) -> Result<()> {
        ensure!(room.signing_key().is_some(), "only the owner can do that");
        match cmd {
            OwnerCmd::Approve { requester } => self.approve_local(room, requester),
            OwnerCmd::Deny { requester } => self.deny_local(room, requester),
            OwnerCmd::Remove { member, purge } => self.remove_local(room, member, purge),
            OwnerCmd::Channel { kind, name } => self.channel_local(room, kind, &name),
            OwnerCmd::Heal { a, b } => self.heal_local(room, a, b),
        }
    }

    /// A room event has arrived under a number we hold another event for. If it really is a
    /// different event signed with the room key, two of the owner's devices each signed
    /// one while out of touch. Everyone keeps the one with the smaller signature, so logs
    /// come out the same; and since members acted on one or the other, an owner's device
    /// says both again (`heal_local`).
    fn room_dup(self: &Arc<Self>, room: &Arc<Room>, ev: SignedEvent, source: Option<PublicKey>) {
        let Ok(Some(mine)) = lock(&self.store).event_at(&room.id, &room.id, ev.seq) else {
            return;
        };
        let (ours, theirs) = (mine.sig.to_bytes(), ev.sig.to_bytes());
        if ours == theirs || ev.verify(&room.id).is_err() {
            return;
        }
        {
            let mut seen = lock(&room.conflicts_seen);
            if seen.len() >= MAX_CONFLICTS || !seen.insert(theirs) {
                return;
            }
        }
        warn!(room = %room.id.fmt_short(), seq = ev.seq, "two different room events with one number");
        if theirs < ours {
            if let Err(err) = lock(&self.store).replace_event(&room.id, &ev) {
                warn!("failed to store a room event: {err:#}");
            }
            *lock(&room.digest) = None;
        }
        // On to everyone else, so that it reaches all who hold the other one; and ours back
        // to where this came from.
        for (id, peer) in lock(&room.peers).iter() {
            match Some(*id) == source {
                true => peer.send(PeerMsg::Events(vec![mine.clone()])),
                false => peer.send(PeerMsg::Events(vec![ev.clone()])),
            }
        }
        if room.signing_key().is_some() {
            {
                let mut heals = lock(&room.heals);
                heals.push((mine, ev));
                self.save_heals(room, &heals);
            }
            self.broadcast_profile();
            let (inner, room) = (self.clone(), room.clone());
            tokio::spawn(async move { inner.run_heals(&room).await });
        }
    }

    fn save_heals(&self, room: &Room, heals: &[(SignedEvent, SignedEvent)]) {
        let key = format!("heal:{}", room.id);
        let store = lock(&self.store);
        let saved = match heals.is_empty() {
            true => store.kv_delete(&key),
            false => postcard::to_stdvec(heals)
                .map_err(Into::into)
                .and_then(|bytes| store.kv_set(&key, &bytes)),
        };
        if let Err(err) = saved {
            warn!("failed to save a room repair: {err:#}");
        }
    }

    /// Has an owner's device say again what conflicting room events said. Tried until it
    /// has been done: the device that should do it may be out of reach for now.
    async fn run_heals(self: &Arc<Self>, room: &Arc<Room>) {
        loop {
            let Some((a, b)) = lock(&room.heals).first().cloned() else {
                return;
            };
            let cmd = OwnerCmd::Heal { a: a.clone(), b };
            let done = match self.owner_route(room) {
                Ok(Route::Here) => self.owner_local(room, cmd),
                Ok(Route::Via(device)) => self.relay(device, room.id, cmd).await,
                Err(err) => Err(err),
            };
            if let Err(err) = done {
                debug!("could not repair the room log yet: {err:#}");
                return;
            }
            let mut heals = lock(&room.heals);
            heals.retain(|(first, _)| first.sig != a.sig);
            self.save_heals(room, &heals);
        }
    }

    /// Says again, as new room events, what two conflicting ones said. A member holds one
    /// of the two and has acted on it; after this everyone has acted on both, last and in
    /// the same order. Anything already said again since is left out, so doing this twice
    /// adds nothing.
    fn heal_local(self: &Arc<Self>, room: &Arc<Room>, a: SignedEvent, b: SignedEvent) -> Result<()> {
        ensure!(
            a.author == room.id && b.author == room.id && a.seq == b.seq && a.sig != b.sig,
            "not two room events with one number"
        );
        let mut pair = [(a.verify(&room.id)?, a), (b.verify(&room.id)?, b)];
        pair.sort_by_key(|(_, ev)| ev.sig.to_bytes());
        let _guard = lock(&room.healing);
        let mut since: Vec<EventBody> = lock(&self.store)
            .events_from(&room.id, &room.id, pair[0].1.seq + 1, 100_000)?
            .iter()
            .filter_map(|ev| postcard::from_bytes::<Event>(&ev.payload).ok())
            .map(|event| event.body)
            .collect();
        for (event, _) in pair {
            if !since.contains(&event.body) {
                self.append_room(room, event.body.clone())?;
                since.push(event.body);
            }
        }
        Ok(())
    }

    /// How many room-key events we hold up to `upto`, and a digest of their signatures.
    fn room_digest(&self, room: &Room, upto: u64) -> (u64, [u8; 32]) {
        let head = lock(&room.state).head(&room.id);
        if let Some(known) = lock(&room.digest).filter(|(n, _)| *n == upto && upto == head) {
            return known;
        }
        let events = lock(&self.store)
            .events_from(&room.id, &room.id, 0, 100_000)
            .unwrap_or_default();
        let mut hasher = blake3::Hasher::new();
        let mut count = 0;
        for ev in events.iter().filter(|ev| ev.seq < upto) {
            hasher.update(&ev.sig.to_bytes());
            count += 1;
        }
        let digest = (count, *hasher.finalize().as_bytes());
        if upto == head {
            *lock(&room.digest) = Some(digest);
        }
        digest
    }

    fn approve_local(self: &Arc<Self>, room: &Arc<Room>, requester: PublicKey) -> Result<()> {
        let requests = {
            let st = lock(&room.state);
            let waiting = room.waiting(&st);
            let req = waiting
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
                waiting
                    .iter()
                    .filter(|r| r.person == req.person && r.requester != requester)
                    .take(MAX_DEVICES - 1)
                    .cloned(),
            );
            requests
        };
        // They will want to connect to us next.
        *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
        room.poke.notify_one();
        for req in requests {
            // The request is settled, and whoever is waiting on it told, when the admission
            // takes effect (`settle_admitted`): on this device or on another.
            self.admit(room, req.requester, req.person, req.name)?;
        }
        Ok(())
    }

    /// An admission has taken effect, signed here or by another device of the owner: the
    /// request that led to it is done with.
    fn settle_admitted(&self, room: &Room, member: &PublicKey) {
        if self.drop_remote_request(room, member) {
            self.emit_room(room);
        }
        let reply = {
            let st = lock(&room.state);
            if !st.join_requests.iter().any(|r| r.requester == *member) {
                return;
            }
            match st.admits.get(member).cloned() {
                Some(admit) => JoinReply::Approved {
                    admit,
                    owner: self.me,
                    room_name: st.name.clone(),
                },
                None => return,
            }
        };
        if let Err(err) = self.close_request(room, member, reply) {
            warn!("failed to settle a join request: {err:#}");
        }
    }

    /// Forgets what another device said of a request that has now been answered. True if
    /// there was something to forget.
    fn drop_remote_request(&self, room: &Room, requester: &PublicKey) -> bool {
        let mut changed = false;
        for list in lock(&room.remote_requests).values_mut() {
            let before = list.len();
            list.retain(|r| r.requester != *requester);
            changed |= list.len() != before;
        }
        changed
    }

    fn deny_local(&self, room: &Room, requester: PublicKey) -> Result<()> {
        // Remembered, so that asking again and again does not reach the owner again and
        // again; and by all the owner's devices, whichever of them is asked.
        let person = {
            let st = lock(&room.state);
            let waiting = room.waiting(&st);
            waiting
                .iter()
                .find(|r| r.requester == requester)
                .map(|r| r.person)
        };
        for who in [Some(requester), person].into_iter().flatten() {
            lock(&self.store).add_declined(&room.id, &who, now_ms())?;
            lock(&room.declined).insert(who);
        }
        self.drop_remote_request(room, &requester);
        self.close_request(room, &requester, JoinReply::Denied)
    }

    fn remove_local(
        self: &Arc<Self>,
        room: &Arc<Room>,
        person: PublicKey,
        purge: bool,
    ) -> Result<()> {
        ensure!(person != self.person(), "you cannot remove yourself");
        let devices = lock(&room.state).devices_of(&person);
        ensure!(!devices.is_empty(), "not a member");
        for member in devices {
            // `upto` is where their log is cut: at what we have seen of it, or at the start.
            let upto = match purge {
                true => 0,
                false => lock(&room.state).head(&member),
            };
            self.append_room(room, EventBody::Remove { member, upto })?;
        }
        Ok(())
    }

    fn channel_local(
        self: &Arc<Self>,
        room: &Arc<Room>,
        kind: ChannelKind,
        name: &str,
    ) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        let id = loop {
            let id: ChannelId = rand::random();
            if !lock(&room.state).channels.iter().any(|c| c.id == id) {
                break id;
            }
        };
        self.append_room(room, EventBody::Channel { id, kind, name })
    }

    // -----------------------------------------------------------------------------------
    // The event log

    /// Appends an event signed with the room key. Only a device of the owner has it.
    fn append_room(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        let secret = room.signing_key().context("not the owner")?;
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
        // Whose device this is comes before anything it says.
        if !matches!(body, EventBody::Cert { .. }) {
            if let Some(cert) = self.owed_cert(room) {
                self.append_own_locked(room, EventBody::Cert { cert }, now_ms())?;
            }
        }
        self.append_own_locked(room, body, ts)
    }

    /// The caller holds `room.append`.
    fn append_own_locked(
        self: &Arc<Self>,
        room: &Arc<Room>,
        body: EventBody,
        ts: u64,
    ) -> Result<()> {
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
        if source.is_some() && ev.author != room.id {
            // Nothing is taken in from someone the person has chosen to ignore. Their log
            // is picked up where it was left if that changes.
            // By what the device proved or what it is said to be: not proving it is no way
            // round being ignored.
            let (person, claimed) = {
                let st = lock(&room.state);
                (st.person_of(&ev.author), st.claimed_of(&ev.author))
            };
            let ignored = lock(&self.ignored);
            if ignored.contains(&person) || ignored.contains(&claimed) {
                return Ok(Applied::Dup);
            }
        }
        let from_room = ev.author == room.id;
        let effects = {
            let mut st = lock(&room.state);
            let event = match st.check(&room.id, &ev)? {
                Check::New(event) => event,
                Check::Dup => {
                    drop(st);
                    if ev.author == room.id {
                        self.room_dup(room, ev, source);
                    }
                    return Ok(Applied::Dup);
                }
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
                                image.held = !image.available
                                    && self.hold_image(&st, &ev.author, image.size, msg.ts);
                                store.put_blob_ref(
                                    &room.id,
                                    &hash,
                                    image.size,
                                    image.available,
                                    image.held,
                                    now_ms(),
                                )?;
                                if !image.available && !image.held {
                                    room.blob_poke.notify_one();
                                }
                            }
                        }
                        store.insert_message(&room.id, &ev.author, ev.seq, msg)?
                    }
                    Effect::Trim { member, from } => {
                        store.trim_author(&room.id, member, *from)?;
                        // And the pictures that only the deleted messages showed.
                        for hash in store.sweep_blobs(&room.id)? {
                            let _ = std::fs::remove_file(self.blob_path(&hash));
                        }
                    }
                    _ => {}
                }
            }
            effects
        };

        for (id, peer) in lock(&room.peers).iter() {
            if Some(*id) != source {
                peer.send(PeerMsg::Events(vec![ev.clone()]));
            }
        }

        let mut changed = false;
        let mut trimmed = false;
        for effect in effects {
            match effect {
                Effect::Message(message) => {
                    let _ = self.ui.send(UiEvent::Message {
                        room_id: room.id.to_string(),
                        message,
                    });
                }
                Effect::Trim { .. } => trimmed = true,
                Effect::Changed => changed = true,
                Effect::Admitted(member) => {
                    changed = true;
                    lock(&room.dial_backoff).remove(&member);
                    room.poke.notify_one();
                    if member == self.me {
                        // The room may know us by an older name. Not from in here: the
                        // caller can be in the middle of a write of its own.
                        let (inner, r) = (self.clone(), room.clone());
                        tokio::spawn(async move {
                            inner.publish_cert(&r);
                            inner.publish_name(&r)
                        });
                    } else if lock(&room.state).person_of(&member) == self.person() {
                        self.hint_sibling(member);
                    }
                    self.settle_admitted(room, &member);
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
        if trimmed {
            // Messages the interface may be showing are gone.
            let _ = self.ui.send(UiEvent::Resync);
        }
        if from_room {
            *lock(&room.digest) = None;
            if room.signing_key().is_some() {
                // The owner's other devices compare room logs.
                self.broadcast_profile();
            }
        }
        Ok(Applied::New)
    }

    /// Whether an image that just appeared in the log should wait to be asked for rather
    /// than be fetched now.
    fn hold_image(&self, st: &RoomState, author: &PublicKey, size: u32, ts: u64) -> bool {
        let person = st.person_of(author);
        if person == self.person() {
            return false;
        }
        let policy = self.policy();
        if size > policy.auto_image_bytes || now_ms().saturating_sub(ts) > policy.auto_image_age {
            return true;
        }
        // One person can only have so much fetched for them in a day.
        let daily = policy.person_daily_bytes as f64;
        let mut budgets = lock(&self.image_budget);
        let budget = budgets
            .entry(person)
            .or_insert_with(|| Bucket::new(daily, daily / 86_400.0));
        !budget.try_take(size as f64)
    }

    fn heads(&self, room: &Room) -> Vec<(PublicKey, u64)> {
        lock(&room.state)
            .heads
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect()
    }

    /// The heads to tell a peer about. For the devices of someone being ignored it claims
    /// to have everything, so that nothing of theirs is sent.
    fn have_heads(&self, room: &Room) -> Vec<(PublicKey, u64)> {
        let ignored = lock(&self.ignored).clone();
        let st = lock(&room.state);
        let mut heads = st.heads.clone();
        if !ignored.is_empty() {
            for (device, member) in &st.members {
                if ignored.contains(&member.person) {
                    heads.insert(*device, u64::MAX);
                }
            }
        }
        heads.into_iter().collect()
    }

    /// Sends a peer everything we have that it reported not having, a frame at a time as
    /// the connection takes them. The room's own events go first: they are what makes the
    /// rest acceptable. Runs until there is nothing left, including what arrived meanwhile.
    async fn send_missing(
        self: Arc<Self>,
        room: Arc<Room>,
        theirs: Vec<(PublicKey, u64)>,
        tx: mpsc::Sender<PeerMsg>,
        budget: Arc<Mutex<Bucket>>,
    ) {
        let mut sent: HashMap<PublicKey, u64> = theirs.into_iter().collect();
        loop {
            let mut mine = self.heads(&room);
            mine.sort_by_key(|(author, _)| (*author != room.id, *author));
            let mut any = false;
            for (author, head) in mine {
                loop {
                    let from = sent.get(&author).copied().unwrap_or(0);
                    if from >= head {
                        break;
                    }
                    let batch = {
                        let store = lock(&self.store);
                        store.events_from(&room.id, &author, from, EVENT_BATCH)
                    };
                    let mut batch = match batch {
                        Ok(batch) => batch,
                        Err(err) => {
                            warn!("failed to read events: {err:#}");
                            return;
                        }
                    };
                    // Never more than fits in a frame, however long the messages are.
                    let mut bytes = 0;
                    let fits = batch
                        .iter()
                        .take_while(|ev| {
                            bytes += ev.payload.len() + 128;
                            bytes <= BATCH_BYTES
                        })
                        .count();
                    batch.truncate(fits.max(1));
                    let Some(last) = batch.last() else { break };
                    sent.insert(author, last.seq + 1);
                    any = true;
                    let bytes: usize = batch.iter().map(|ev| ev.payload.len()).sum();
                    let wait = lock(&budget).take(bytes as f64);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    if tx.send(PeerMsg::Events(batch)).await.is_err() {
                        return;
                    }
                }
            }
            if !any {
                return;
            }
        }
    }

    // -----------------------------------------------------------------------------------
    // Member connections

    async fn dial_loop(self: Arc<Self>, room: Arc<Room>) {
        let mut tick = 0u32;
        loop {
            let policy = self.policy();
            if self.awake(&room) {
                *lock(&room.last_awake) = Some(Instant::now());
            } else if lock(&room.last_awake).is_none_or(|at| at.elapsed() >= DOZE_WAKE_EVERY) {
                // Data saver: time for a room nobody is looking at to check in.
                *lock(&room.last_awake) = Some(Instant::now());
                *lock(&room.awake_until) = Instant::now() + DOZE_WAKE_FOR;
            } else {
                let peers: Vec<Peer> = lock(&room.peers).drain().map(|(_, p)| p).collect();
                if !peers.is_empty() {
                    for peer in peers {
                        peer.conn.close(0u32.into(), b"asleep");
                    }
                    self.emit_room(&room);
                }
                tokio::select! {
                    _ = tokio::time::sleep(DIAL_TICK) => {}
                    _ = room.poke.notified() => {}
                }
                continue;
            }

            let (mut targets, owner): (HashSet<PublicKey>, Option<PublicKey>) = {
                let st = lock(&room.state);
                (
                    st.members
                        .iter()
                        .filter(|(_, m)| m.active)
                        .map(|(id, _)| *id)
                        .chain(st.owner)
                        .collect(),
                    st.owner,
                )
            };
            targets.remove(&self.me);
            // With more devices in the room than that, not everyone connects to everyone:
            // each keeps a handful of connections and events travel on through them.
            let large = targets.len() > policy.peers_want;
            let connected: HashSet<PublicKey> = lock(&room.peers).keys().copied().collect();
            let mut slots = match large {
                true => policy
                    .peers_want
                    .saturating_sub(connected.len() + lock(&room.dialing).len()),
                false => usize::MAX,
            };
            let voice_mates = self.voice_mates(&room);
            let mut order: Vec<PublicKey> = targets
                .into_iter()
                .filter(|id| !connected.contains(id))
                .collect();
            if large {
                // Our own devices, then a different pick of the others each time. With no
                // connection at all the owner comes first: it is sure to know everyone.
                let mine = lock(&self.known_siblings).clone();
                let alone = connected.is_empty();
                order.sort_by_cached_key(|id| {
                    (
                        !(alone && Some(*id) == owner),
                        !mine.contains(id),
                        rand::random::<u32>(),
                    )
                });
            }
            let now = Instant::now();
            for target in order {
                // Voice goes directly, so those in our channel are dialled whatever else.
                let must = voice_mates.contains(&target);
                if slots == 0 && !must {
                    continue;
                }
                let ready = lock(&room.dial_backoff)
                    .get(&target)
                    .is_none_or(|(_, at)| *at <= now);
                if !ready || !lock(&room.dialing).insert(target) {
                    continue;
                }
                if !must {
                    slots = slots.saturating_sub(1);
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
            if tick.is_multiple_of(policy.have_ticks) {
                let heads = self.have_heads(&room);
                for peer in lock(&room.peers).values() {
                    peer.send(PeerMsg::Have {
                        heads: heads.clone(),
                    });
                }
            }
            // Voice presence that reaches people through others has to be kept fresh, and
            // forgotten when it is not.
            if large && lock(&self.voice).at.is_some_and(|(r, _)| r == room.id) {
                self.send_presence(&room);
            }
            let lapsed = {
                let mut seen = lock(&room.voice_seen);
                let mut lapsed = false;
                for entry in seen.values_mut() {
                    if entry.channel.is_some() && entry.live().is_none() {
                        entry.channel = None;
                        lapsed = true;
                    }
                }
                lapsed
            };
            if lapsed {
                self.emit_room(&room);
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
        ensure!(self.awake(room), "this room is resting to save data");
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
        let starting = self.begin_handshake(peer)?;
        let (mut send, recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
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
        ensure!(self.make_room_for(&room, &peer), "enough connections already");
        let admit = self.my_admit(&room)?;
        write_frame(
            &mut send,
            &PeerMsg::Hello {
                room: room.id,
                admit,
            },
        )
        .await?;
        drop(starting);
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
        let policy = self.policy();
        let (tx, mut rx) = mpsc::channel::<PeerMsg>(PEER_QUEUE);
        // Catching the peer up has a queue of its own: it fills only as fast as the
        // connection empties it, and new events do not wait behind it.
        let (sync_tx, mut sync_rx) = mpsc::channel::<PeerMsg>(2);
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
                    stream: None,
                    voice_rate: Bucket::new(100.0, 75.0),
                    since: Instant::now(),
                },
            );
        }
        lock(&room.dial_backoff).remove(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), we_dialed, "peer connected");
        let _ = tx.try_send(PeerMsg::Have {
            heads: self.have_heads(room),
        });
        if let Some(msg) = self.voice_msg(room) {
            let _ = tx.try_send(msg);
        }
        self.emit_room(room);
        // Someone new to ask for images we are missing.
        room.blob_poke.notify_one();

        let writer = tokio::spawn(async move {
            loop {
                let msg = tokio::select! {
                    biased;
                    msg = rx.recv() => msg,
                    msg = sync_rx.recv() => msg,
                };
                let Some(msg) = msg else { break };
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

        // Further streams on the connection are requests for images. Only so many are
        // answered at once, and only so many bytes: the rest wait unopened, or are told to
        // look elsewhere.
        let streams = {
            let (inner, r, conn) = (self.clone(), room.clone(), conn.clone());
            let slots = Arc::new(Semaphore::new(policy.serve_parallel));
            let upload = Arc::new(Mutex::new(Bucket::new(
                policy.serve_burst as f64,
                policy.serve_rate as f64,
            )));
            tokio::spawn(async move {
                loop {
                    let Ok(slot) = slots.clone().acquire_owned().await else {
                        break;
                    };
                    let Ok((send, recv)) = conn.accept_bi().await else {
                        break;
                    };
                    let (inner, r, upload) = (inner.clone(), r.clone(), upload.clone());
                    tokio::spawn(async move {
                        let mut recv = recv;
                        let Ok(Ok(request)) =
                            timeout(HANDSHAKE_TIMEOUT, read_frame_bytes(&mut recv)).await
                        else {
                            return;
                        };
                        if request == WATCH_REQUEST {
                            // Lasts as long as they watch: not one of the image slots.
                            drop(slot);
                            if let Err(err) = inner.serve_watch(&r, peer, conn_id, send, recv).await {
                                debug!("stopped sending video: {err:#}");
                            }
                            return;
                        }
                        if let Err(err) = inner.serve_blob(&r, &request, send, &upload).await {
                            debug!("image request failed: {err:#}");
                        }
                        drop(slot);
                    });
                }
            })
        };

        // What one peer may send us and ask of us. Each allows a burst big enough for any
        // real catching up, then a steady rate. Past it we simply read more slowly, so the
        // excess waits at their end instead of filling our disk and everyone's screen.
        let mut events_in = Bucket::new(20_000.0, 20.0);
        let mut bytes_in = Bucket::new(32.0 * 1024.0 * 1024.0, 128.0 * 1024.0);
        let mut haves = Bucket::new(4.0, 0.2);
        let mut voice_changes = Bucket::new(6.0, 1.0);
        let sync_budget = Arc::new(Mutex::new(Bucket::new(
            32.0 * 1024.0 * 1024.0,
            256.0 * 1024.0,
        )));
        let mut sync: Option<JoinHandle<()>> = None;
        let mut last_gap_request: Option<Instant> = None;
        loop {
            let Ok(msg) = read_frame_bytes(&mut recv).await.and_then(|b| PeerMsg::decode(&b)) else {
                break;
            };
            match msg {
                PeerMsg::Hello { .. } => break,
                PeerMsg::Have { heads } => {
                    if heads.len() > 4096 {
                        break;
                    }
                    // One catch-up at a time: one that is running already sends everything
                    // this would, and whatever arrives while it does.
                    if sync.as_ref().is_none_or(|task| task.is_finished()) {
                        let wait = haves.take(1.0);
                        if !wait.is_zero() {
                            tokio::time::sleep(wait).await;
                        }
                        sync = Some(tokio::spawn(self.clone().send_missing(
                            room.clone(),
                            heads,
                            sync_tx.clone(),
                            sync_budget.clone(),
                        )));
                    }
                }
                PeerMsg::Events(events) => {
                    let mut gap = false;
                    let count = events.len();
                    let mut bytes = 0;
                    for ev in events {
                        bytes += ev.payload.len();
                        match self.apply(room, ev, Some(peer)) {
                            Ok(Applied::Gap) => gap = true,
                            Ok(_) => {}
                            Err(err) => debug!("rejected event: {err:#}"),
                        }
                    }
                    if gap && last_gap_request.is_none_or(|at| at.elapsed() > Duration::from_secs(2)) {
                        last_gap_request = Some(Instant::now());
                        let _ = tx.try_send(PeerMsg::Have {
                            heads: self.have_heads(room),
                        });
                    }
                    let wait = events_in
                        .take(count as f64)
                        .max(bytes_in.take(bytes as f64));
                    if !wait.is_zero() {
                        tokio::time::sleep(wait.min(Duration::from_secs(30))).await;
                    }
                }
                PeerMsg::Voice { channel, muted, stream } => {
                    let wait = voice_changes.take(1.0);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    if let Some(p) = lock(&room.peers).get_mut(&peer) {
                        if p.conn_id == conn_id {
                            p.voice = channel;
                            p.muted = muted;
                            p.stream = stream
                                .filter(|_| channel.is_some())
                                .map(|title| title.chars().take(MAX_STREAM_TITLE).collect());
                        }
                    }
                    // Our screen is for those in the channel with us.
                    let ours = lock(&self.voice).at.filter(|(r, _)| *r == room.id);
                    if ours.map(|(_, c)| c) != channel {
                        self.drop_viewer(peer, conn_id);
                    }
                    self.emit_room(room);
                }
            }
        }

        if let Some(task) = sync {
            task.abort();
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
            self.drop_viewer(peer, conn_id);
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
                stream: v.stream.clone(),
            })
    }

    /// Tells a room's members where we are in voice, or that we are not.
    fn announce_voice(&self, room: &Room) {
        let msg = self.voice_msg(room).unwrap_or(PeerMsg::Voice {
            channel: None,
            muted: false,
            stream: None,
        });
        for peer in lock(&room.peers).values() {
            peer.send(msg.clone());
        }
        if self.is_large(room) {
            self.send_presence(room);
        }
        self.emit_room(room);
    }

    /// Whether the room has more devices than connect to each other directly.
    fn is_large(&self, room: &Room) -> bool {
        let devices = lock(&room.state)
            .members
            .iter()
            .filter(|(_, m)| m.active)
            .count();
        devices > self.policy().peers_want + 1
    }

    /// Hands every peer a signed note of where we are in voice, for them to pass on to the
    /// members we are not connected to.
    fn send_presence(&self, room: &Room) {
        let (channel, muted) = {
            let v = lock(&self.voice);
            (
                v.at.filter(|(r, _)| *r == room.id).map(|(_, channel)| channel),
                v.muted,
            )
        };
        let note = VoiceNote::create(&room.id, &self.secret, channel, muted, now_ms());
        let Ok(body) = postcard::to_stdvec(&note) else {
            return;
        };
        let mut buf = Vec::with_capacity(body.len() + 1);
        buf.push(PRESENCE_TAG);
        buf.extend_from_slice(&body);
        let buf = Bytes::from(buf);
        for peer in lock(&room.peers).values() {
            let _ = peer.conn.send_datagram(buf.clone());
        }
    }

    /// A voice note about some member arrived from `from`. If it is news it is recorded and
    /// passed on.
    fn on_presence(&self, room: &Room, from: PublicKey, data: Bytes) {
        let Ok(note) = postcard::from_bytes::<VoiceNote>(&data[1..]) else {
            return;
        };
        if note.device == self.me || !lock(&room.state).is_active(&note.device) {
            return;
        }
        // Newer than the last one, and not so soon after it that passing these on could
        // be made into a flood.
        let news = lock(&room.voice_seen)
            .get(&note.device)
            .is_none_or(|old| note.stamp > old.stamp && old.at.elapsed() >= PRESENCE_MIN_GAP);
        if !news || note.verify(&room.id).is_err() {
            return;
        }
        let before = lock(&room.voice_seen).insert(
            note.device,
            Seen {
                channel: note.channel,
                muted: note.muted,
                stamp: note.stamp,
                at: Instant::now(),
            },
        );
        for (id, peer) in lock(&room.peers).iter() {
            if *id != from && *id != note.device {
                let _ = peer.conn.send_datagram(data.clone());
            }
        }
        let before = before.map_or((None, false), |old| (old.live(), old.muted));
        if before != (note.channel, note.muted) && (before.0.is_some() || note.channel.is_some()) {
            self.emit_room(room);
            // They may be someone to connect to now.
            room.poke.notify_one();
        }
    }

    fn on_datagram(&self, room: &Room, peer: PublicKey, data: Bytes) {
        match data.first() {
            Some(&VOICE_TAG) => self.on_voice(room, peer, data),
            Some(&PRESENCE_TAG) => self.on_presence(room, peer, data),
            _ => {}
        }
    }

    fn on_voice(&self, room: &Room, peer: PublicKey, data: Bytes) {
        if data.len() < 6 || data.len() > 5 + MAX_VOICE_FRAME {
            return;
        }
        let Some((_, channel)) = lock(&self.voice).at.filter(|(r, _)| *r == room.id) else {
            return;
        };
        // In our channel, and not sending more frames than speech makes.
        let wanted = lock(&room.peers)
            .get_mut(&peer)
            .is_some_and(|p| p.voice == Some(channel) && p.voice_rate.try_take(1.0));
        if !wanted {
            return;
        }
        let (person, claimed) = {
            let st = lock(&room.state);
            (st.person_of(&peer), st.claimed_of(&peer))
        };
        {
            let ignored = lock(&self.ignored);
            if ignored.contains(&person) || ignored.contains(&claimed) {
                return;
            }
        }
        let gain = lock(&self.volumes).get(&person).copied().unwrap_or(1.0);
        if gain <= 0.0 {
            return;
        }
        let seq = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        let _ = self.voice_tx.try_send(VoicePacket {
            peer,
            seq,
            data: data.slice(5..),
            gain,
        });
    }

    // -----------------------------------------------------------------------------------
    // Joining

    /// Owner side of a join request arriving on the room's endpoint.
    async fn accept_join(self: &Arc<Self>, room: &Arc<Room>, conn: Connection) -> Result<()> {
        let requester = conn.remote_id();
        let starting = self.begin_handshake(requester)?;
        let (mut send, req) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let req = JoinRequest::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, req))
        })
        .await
        .context("handshake timed out")??;
        drop(starting);
        let name = req.name.trim().to_string();
        check_name(&name)?;
        let person = match &req.cert {
            Some(cert) => {
                cert.verify(&requester)?;
                cert.person
            }
            None => requester,
        };
        self.expire_requests(room);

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
            // It will want to connect to us next.
            *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
            room.poke.notify_one();
        }
        let mut waiting = false;
        let mut fresh = false;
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
                let asked = st.join_requests.iter().any(|r| r.requester == requester);
                // Another device of someone already waiting goes with their request.
                let vouched =
                    req.cert.is_some() && st.join_requests.iter().any(|r| r.person == person);
                let declined = {
                    let declined = lock(&room.declined);
                    declined.contains(&requester) || declined.contains(&person)
                };
                let has_code = lock(&room.invite).is_none_or(|token| req.token == Some(token));
                let open = room.accepting.load(Ordering::Relaxed);
                if declined {
                    // The owner has answered this one. They are not asked again.
                    JoinReply::Denied
                } else if !asked && !vouched && !has_code && req.cert.is_some() {
                    // A linked device hears of the room from the person's other devices,
                    // without the code. It gets no answer and keeps trying; it is let in
                    // once the person is.
                    bail!("a linked device without the invite code");
                } else if !asked
                    && (!(vouched || has_code && open)
                        || st.join_requests.len() >= MAX_JOIN_REQUESTS)
                {
                    // No current code, a room that is not taking requests, or a full list.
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
                            // Still interested: this is what keeps it from lapsing.
                            r.ts = row.ts;
                        }
                        None => {
                            st.join_requests.push(row);
                            fresh = true;
                        }
                    }
                    let mut waiters = lock(&room.waiters);
                    for list in waiters.values_mut() {
                        list.retain(|w: &mpsc::UnboundedSender<JoinReply>| !w.is_closed());
                    }
                    let total: usize = waiters.values().map(|list| list.len()).sum();
                    let list = waiters.entry(requester).or_default();
                    // Only so many are kept open for an answer. The rest hear it the next
                    // time they ask, which is every few seconds.
                    if total < MAX_JOIN_WAITERS && list.len() < MAX_JOIN_WAITERS_EACH {
                        list.push(tx);
                        waiting = true;
                    }
                    JoinReply::Info { room_name }
                }
            }
        };
        write_frame(&mut send, &first).await?;
        if matches!(first, JoinReply::Info { .. }) {
            self.emit_room(room);
        }
        if fresh {
            // The person's other devices show it too.
            self.broadcast_profile();
        }
        if waiting {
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

    /// Drops join requests whose sender stopped asking a week ago.
    fn expire_requests(&self, room: &Room) {
        let cutoff = now_ms().saturating_sub(JOIN_REQUEST_TTL);
        let stale: Vec<PublicKey> = {
            let mut st = lock(&room.state);
            let waiters = lock(&room.waiters);
            let live = |id: &PublicKey| {
                waiters
                    .get(id)
                    .is_some_and(|list| list.iter().any(|w| !w.is_closed()))
            };
            let stale: Vec<PublicKey> = st
                .join_requests
                .iter()
                .filter(|r| r.ts < cutoff && !live(&r.requester))
                .map(|r| r.requester)
                .collect();
            st.join_requests.retain(|r| !stale.contains(&r.requester));
            stale
        };
        if stale.is_empty() {
            return;
        }
        for requester in &stale {
            if let Err(err) = lock(&self.store).delete_join_request(&room.id, requester) {
                warn!("failed to drop an old join request: {err:#}");
            }
        }
        self.emit_room(room);
        self.broadcast_profile();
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
        self.broadcast_profile();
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
        let token = *lock(&room.invite);
        write_frame(&mut send, &JoinRequest { name, cert, token }).await?;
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
        let rooms = lock(&self.store).set_blob_have(hash, now_ms())?;
        for room in rooms {
            let _ = self.ui.send(UiEvent::Image {
                room_id: room.to_string(),
                hash: to_hex(hash),
            });
        }
        Ok(())
    }

    /// Deletes the images that have been here longest until what is left fits the limit in
    /// the settings. They stay in the conversation, to be fetched again if asked for.
    fn trim_cache(&self) {
        let cap = self.policy().cache_bytes;
        let store = lock(&self.store);
        let Ok(mut total) = store.blob_bytes() else {
            return;
        };
        while total > cap {
            let batch = store.oldest_blobs(32).unwrap_or_default();
            if batch.is_empty() {
                return;
            }
            for (hash, size) in batch {
                if total <= cap {
                    return;
                }
                if store.drop_blob(&hash).is_err() {
                    return;
                }
                let _ = std::fs::remove_file(self.blob_path(&hash));
                total = total.saturating_sub(size as u64);
            }
        }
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
                    self.trim_cache();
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

    /// Answers a request for an image, if it is one this room refers to and the peer has
    /// not already had more from us than its allowance.
    async fn serve_blob(
        &self,
        room: &Room,
        request: &[u8],
        mut send: SendStream,
        upload: &Mutex<Bucket>,
    ) -> Result<()> {
        let req: BlobRequest = postcard::from_bytes(request)?;
        let have = lock(&self.store)
            .blob_ref(&room.id, &req.hash)?
            .is_some_and(|(_, have)| have);
        let size = lock(&self.store)
            .blob_ref(&room.id, &req.hash)?
            .map_or(0, |(size, _)| size);
        let data = match have && lock(upload).try_take(size as f64) {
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

    /// Sends what we are showing of our screen to a member who asked, for as long as they
    /// keep the stream open and we keep showing.
    async fn serve_watch(
        &self,
        room: &Room,
        peer: PublicKey,
        conn_id: u64,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        // To those in the channel with us, and no more of them than we can send to.
        let showing = {
            let v = lock(&self.voice);
            v.at.filter(|(r, _)| *r == room.id && v.stream.is_some())
                .map(|(_, channel)| channel)
        };
        let allowed = showing.is_some()
            && lock(&room.peers)
                .get(&peer)
                .is_some_and(|p| p.conn_id == conn_id && p.voice == showing);
        let queue = Arc::new(ViewerQueue::default());
        let admitted = allowed && {
            let mut viewers = lock(&self.viewers);
            let room_for_one = viewers.len() < MAX_VIEWERS || viewers.contains_key(&peer);
            if room_for_one {
                // Asking again replaces what they were being sent before.
                viewers.insert(
                    peer,
                    Viewer {
                        conn_id,
                        queue: queue.clone(),
                        need_key: true,
                    },
                );
            }
            room_for_one
        };
        if !admitted {
            write_frame(&mut send, &WatchReply::No).await?;
            send.finish()?;
            return Ok(());
        }
        let viewers = lock(&self.viewers).len();
        self.demand.send_modify(|d| {
            d.viewers = viewers;
            d.key += 1;
        });
        self.emit_my_voice();

        let sending = async {
            write_frame(&mut send, &WatchReply::Ok { codec: "h264".into() }).await?;
            while let Some(frame) = queue.next().await {
                let mut head = [0u8; 13];
                head[..4].copy_from_slice(&(frame.data.len() as u32).to_le_bytes());
                head[4] = if frame.key { VIDEO_KEY } else { 0 };
                head[5..].copy_from_slice(&frame.ts.to_le_bytes());
                timeout(VIDEO_WRITE_TIMEOUT, async {
                    send.write_all(&head).await?;
                    send.write_all(&frame.data).await
                })
                .await
                .context("timed out")??;
            }
            anyhow::Ok(())
        };
        let result = tokio::select! {
            result = sending => result,
            // They closed their side: no longer watching.
            _ = recv.read_to_end(64) => Ok(()),
        };
        let _ = send.finish();
        // Unless they have asked again since and this is no longer their place.
        let gone = {
            let mut viewers = lock(&self.viewers);
            let ours = viewers.get(&peer).is_some_and(|v| Arc::ptr_eq(&v.queue, &queue));
            if ours {
                viewers.remove(&peer);
            }
            ours.then(|| viewers.len())
        };
        if let Some(left) = gone {
            self.demand.send_modify(|d| d.viewers = left);
            self.emit_my_voice();
        }
        result
    }

    /// Stops sending our screen to one device, if that is its connection.
    fn drop_viewer(&self, peer: PublicKey, conn_id: u64) {
        let left = {
            let mut viewers = lock(&self.viewers);
            if viewers.get(&peer).is_none_or(|v| v.conn_id != conn_id) {
                return;
            }
            viewers.remove(&peer);
            viewers.len()
        };
        self.demand.send_modify(|d| d.viewers = left);
        self.emit_my_voice();
    }

    // -----------------------------------------------------------------------------------
    // One person, several devices

    fn profile_state(&self) -> ProfileState {
        let mut devices: Vec<PublicKey> = lock(&self.known_siblings).iter().copied().collect();
        devices.push(self.me);
        let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
        // Each lock let go before the next is taken: a guard made inside the struct below
        // would be held to the end of it.
        let name = lock(&self.name).clone();
        let joined = lock(&self.store).profile_rooms().unwrap_or_default();
        ProfileState {
            name: name.map(|name| (name, self.name_ts.load(Ordering::Relaxed))),
            rooms: joined,
            devices,
            keys: rooms
                .iter()
                .filter_map(|r| Some((r.id, r.signing_key()?.to_bytes())))
                .collect(),
            requests: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let st = lock(&r.state);
                    (r.id, st.join_requests.iter().map(ask).collect::<Vec<_>>())
                })
                .filter(|(_, list)| !list.is_empty())
                .collect(),
            gates: rooms
                .iter()
                .filter(|r| r.secret.is_some())
                .map(|r| (r.id, *lock(&r.invite), r.accepting.load(Ordering::Relaxed)))
                .collect(),
            declined: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let (cleared, who) = self.declined_state(&r.id);
                    (r.id, cleared, who)
                })
                .filter(|(_, cleared, who)| *cleared > 0 || !who.is_empty())
                .collect(),
            hosting: rooms
                .iter()
                .filter(|r| r.key_copy.get().is_some() && lock(&r.router).is_some())
                .map(|r| r.id)
                .collect(),
            logs: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let head = lock(&r.state).head(&r.id);
                    let (count, digest) = self.room_digest(r, head);
                    (r.id, count, digest)
                })
                .collect(),
            old: false,
        }
    }

    /// When a room's list of people turned away was last emptied, and who is on it since.
    fn declined_state(&self, room: &RoomId) -> (u64, Declined) {
        let store = lock(&self.store);
        let cleared = store
            .kv_get(&format!("declined_cleared:{room}"))
            .ok()
            .flatten()
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map_or(0, u64::from_le_bytes);
        (cleared, store.declined_since(room).unwrap_or_default())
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

    /// Notes a device that a room claims is this person's, to be tried. It is remembered as
    /// one of ours (`learn_sibling`) only when a connection to it has proved that.
    fn hint_sibling(&self, device: PublicKey) {
        if device == self.me || lock(&self.known_siblings).contains(&device) {
            return;
        }
        let mut hints = lock(&self.sibling_hints);
        if hints.len() < MAX_SIBLING_HINTS && hints.insert(device) {
            self.profile_poke.notify_one();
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
            targets.extend(lock(&self.sibling_hints).iter().copied());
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
        let starting = self.begin_handshake(peer)?;
        let (mut send, recv, first) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let first: LinkMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, first))
        })
        .await
        .context("handshake timed out")??;
        drop(starting);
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
                    modern: false,
                    keys: HashSet::new(),
                    hosting: HashSet::new(),
                },
            );
        }
        self.learn_sibling(peer);
        lock(&self.sibling_hints).remove(&peer);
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
        while let Ok(bytes) = read_frame_bytes(&mut recv).await {
            match LinkMsg::decode(&bytes) {
                Ok(LinkMsg::State(state)) => {
                    if let Some(sibling) = lock(&self.siblings)
                        .get_mut(&peer)
                        .filter(|s| s.conn_id == conn_id)
                    {
                        sibling.modern = !state.old;
                        sibling.keys = state.keys.iter().map(|(room, _)| *room).collect();
                        sibling.hosting = state.hosting.iter().copied().collect();
                    }
                    for id in &state.hosting {
                        if let Some(room) = lock(&self.rooms).get(id) {
                            room.stood_in.store(true, Ordering::Relaxed);
                        }
                    }
                    if let Err(err) = self.merge_profile(peer, state).await {
                        warn!("failed to take on changes from another device: {err:#}");
                    }
                }
                Ok(LinkMsg::Do { id, room, cmd }) => {
                    // Done here or not at all: passing it on again could go round in circles.
                    let room = lock(&self.rooms).get(&room).cloned();
                    let done = match room {
                        Some(room) => self.owner_local(&room, cmd),
                        None => Err(anyhow!("your other device is not in this chatroom")),
                    };
                    let error = done.err().map(|err| format!("{err:#}"));
                    let _ = tx.send(LinkMsg::Done { id, error });
                }
                Ok(LinkMsg::RoomLog { room, events }) => {
                    let Some(room) = lock(&self.rooms).get(&room).cloned() else {
                        continue;
                    };
                    for ev in events {
                        if ev.author == room.id {
                            // Anything that differs from what we hold comes to light here.
                            let _ = self.apply(&room, ev, Some(peer));
                        }
                    }
                }
                Ok(LinkMsg::Done { id, error }) => {
                    if let Some(waiting) = lock(&self.relays).remove(&id) {
                        let _ = waiting.send(error);
                    }
                }
                _ => break,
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
    async fn merge_profile(self: &Arc<Self>, from: PublicKey, theirs: ProfileState) -> Result<()> {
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
        // The keys of the person's own chatrooms, for the ones this device is in.
        for (id, key) in theirs.keys.into_iter().take(1024) {
            let key = SecretKey::from_bytes(&key);
            let Some(room) = lock(&self.rooms).get(&id).cloned() else {
                continue;
            };
            if key.public() != id || room.signing_key().is_some() {
                continue;
            }
            lock(&self.store).secret_set(&format!("roomkey:{id}"), &key.to_bytes())?;
            let _ = room.key_copy.set(key);
            // Now the others can count on this device to sign.
            changed = true;
        }
        // Who is waiting to get in, as far as the sending device has been asked.
        let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
        for room in &rooms {
            let waiting: Vec<JoinAsk> = theirs
                .requests
                .iter()
                .find(|(id, _)| *id == room.id)
                .map(|(_, list)| list.iter().take(MAX_JOIN_REQUESTS).cloned().collect())
                .unwrap_or_default();
            let differs = {
                let mut remote = lock(&room.remote_requests);
                let differs = remote.get(&from).map_or(&[][..], |l| &l[..]) != &waiting[..];
                match waiting.is_empty() {
                    true => remote.remove(&from),
                    false => remote.insert(from, waiting),
                };
                differs
            };
            if differs {
                self.emit_room(room);
            }
        }
        // The invite code and whether requests are taken, from the device the room was
        // made on to those that may stand in for it.
        for (id, token, accepting) in theirs.gates.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.secret.is_some() || room.signing_key().is_none() {
                continue;
            }
            let was = (*lock(&room.invite), room.accepting.load(Ordering::Relaxed));
            if was == (token, accepting) {
                continue;
            }
            self.set_invite(room, token)?;
            {
                let store = lock(&self.store);
                let key = format!("closed:{id}");
                match accepting {
                    true => store.kv_delete(&key)?,
                    false => store.kv_set(&key, &[1])?,
                }
            }
            room.accepting.store(accepting, Ordering::Relaxed);
            self.emit_room(room);
        }
        // Room logs that are as long as ours and not the same: each sends the other its own,
        // and what differs is found and repaired (`room_dup`).
        for (id, count, digest) in theirs.logs.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.signing_key().is_none() || count > lock(&room.state).head(&id) {
                continue;
            }
            if self.room_digest(room, count) == (count, digest) {
                continue;
            }
            {
                let mut sent = lock(&room.log_sent);
                if sent.get(&from).is_some_and(|at| at.elapsed() < ROOM_LOG_EVERY) {
                    continue;
                }
                sent.insert(from, Instant::now());
            }
            let events = lock(&self.store).events_from(&id, &id, 0, 100_000)?;
            let Some(tx) = lock(&self.siblings).get(&from).map(|s| s.tx.clone()) else {
                continue;
            };
            let mut batch = Vec::new();
            let mut bytes = 0;
            for ev in events.into_iter().filter(|ev| ev.seq < count) {
                bytes += ev.payload.len() + 128;
                batch.push(ev);
                if bytes >= BATCH_BYTES {
                    let events = std::mem::take(&mut batch);
                    let _ = tx.send(LinkMsg::RoomLog { room: id, events });
                    bytes = 0;
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(LinkMsg::RoomLog { room: id, events: batch });
            }
        }
        // Who has been turned away, so that every device of the owner turns them away.
        for (id, cleared, who) in theirs.declined.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.signing_key().is_none() {
                continue;
            }
            let (mine, _) = self.declined_state(&id);
            let cleared = cleared.max(mine);
            let mut differs = false;
            if cleared > mine {
                let left: HashSet<PublicKey> = {
                    let store = lock(&self.store);
                    store.clear_declined_upto(&id, cleared)?;
                    store.kv_set(&format!("declined_cleared:{id}"), &cleared.to_le_bytes())?;
                    store.declined(&id)?.into_iter().collect()
                };
                *lock(&room.declined) = left;
                differs = true;
            }
            for (person, ts) in who.into_iter().take(4096) {
                if ts <= cleared || lock(&room.declined).contains(&person) {
                    continue;
                }
                lock(&self.store).add_declined(&id, &person, ts)?;
                lock(&room.declined).insert(person);
                differs = true;
                // Anyone of theirs waiting here has their answer.
                let waiting: Vec<PublicKey> = lock(&room.state)
                    .join_requests
                    .iter()
                    .filter(|r| r.requester == person || r.person == person)
                    .map(|r| r.requester)
                    .collect();
                for requester in waiting {
                    self.close_request(room, &requester, JoinReply::Denied)?;
                }
            }
            if differs {
                self.emit_room(room);
                changed = true;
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
