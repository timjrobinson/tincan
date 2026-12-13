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

mod blobs;
mod heal;
mod join;
mod limits;
mod link;
mod log;
mod owner;
mod peer;
mod post;
mod profile;
mod room;
mod screen;
mod settings;
mod standby;
mod voice;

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
}

impl Inner {
    pub(super) fn policy(&self) -> Policy {
        lock(&self.settings).policy()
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
