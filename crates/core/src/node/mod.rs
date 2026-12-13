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
    Endpoint, EndpointAddr, RelayMode, SecretKey,
};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch, Notify, Semaphore},
    task::AbortHandle,
    time::timeout,
};
use tracing::{debug, warn};

use crate::{
    error::Code,
    event::*,
    ids::*,
    image::*,
    settings::*,
    state::{Check, Effect, Message, RoomState, Status},
    store::{keys, open_vault, wrap_vault, NewBlob, RoomRow, SecretBytes, Store},
    view::*,
    wire::*,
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

pub use link::LinkOffer;
pub use post::Picture;

use limits::{loses_tie, Backoff, Bucket, Budget, Handshakes};
use screen::{Showing, Viewer};
use voice::PRESENCE_TTL;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DIAL_TICK: Duration = Duration::from_secs(5);
/// A connection this new is not dropped to make room for another.
const PEER_MIN_AGE: Duration = Duration::from_secs(10);
/// With data saver on, a chatroom that is not being looked at stays connected this long
/// after it was, and otherwise checks in briefly every so often.
const DOZE_LINGER: Duration = Duration::from_secs(300);
const DOZE_WAKE_EVERY: Duration = Duration::from_secs(900);
const DOZE_WAKE_FOR: Duration = Duration::from_secs(45);
/// The most event bytes put in one frame. Well under `MAX_FRAME`, whatever the events are.
const BATCH_BYTES: usize = 256 * 1024;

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
    Store::open(&data_dir.join(DB_FILE))?.has_password()
}

const DB_FILE: &str = "tincan.db";

/// Held for as long as a node runs on a data directory, so that a second one cannot: two
/// would sign with the same key and take the same numbers.
fn claim_data_dir(data_dir: &std::path::Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data_dir.join("tincan.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(Code::InUse.error("Tincan is already running on this data"))
        }
        // A file system without locks (some network shares): nothing to hold on to.
        Err(std::fs::TryLockError::Error(err)) => {
            warn!("could not lock the data directory: {err}");
            Ok(file)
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

/// An opus frame from someone in our voice channel.
#[derive(Debug, Clone)]
pub struct VoicePacket {
    /// The device speaking.
    pub peer: DeviceId,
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
    me: DeviceId,
    /// Who this device belongs to.
    identity: Mutex<Identity>,
    blob_dir: PathBuf,
    /// When the name was chosen, for settling it between a person's devices.
    name_ts: AtomicU64,
    /// The person's other devices: all we know of, and those connected now.
    known_siblings: Mutex<HashSet<DeviceId>>,
    /// Devices a room says are this person's. Worth dialing, but a room's owner can say
    /// anything: they count as ours only once they have shown a certificate.
    sibling_hints: Mutex<HashSet<DeviceId>>,
    siblings: Mutex<HashMap<DeviceId, Sibling>>,
    sibling_dialing: Mutex<HashSet<DeviceId>>,
    sibling_backoff: Mutex<Backoff>,
    profile_poke: Notify,
    /// The code currently on offer to a new device.
    link_offer: Mutex<Option<link::Offer>>,
    /// Woken when the name changes: a device that has just been linked waits for it.
    name_changed: Notify,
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
    demand: watch::Sender<StreamDemand>,
    conn_ids: AtomicU64,
    settings: Mutex<Settings>,
    /// Held while the settings are changed, so that two changes cannot each start from
    /// the same old copy.
    settings_write: Mutex<()>,
    /// From the settings, in the form the hot paths want: who is ignored, and how loud
    /// everyone else is where that is not the usual.
    ignored: Mutex<HashSet<PersonId>>,
    volumes: Mutex<HashMap<PersonId, f32>>,
    /// The chatroom the person is looking at, as far as the interface has said.
    focus: Mutex<Option<RoomId>>,
    /// What this device may post, and how often it may change its name.
    send_limit: Mutex<Bucket>,
    rename_limit: Mutex<Bucket>,
    /// Image bytes fetched unasked for each person, against their daily allowance.
    image_budget: Mutex<HashMap<PersonId, Bucket>>,
    handshakes: Arc<Mutex<Handshakes>>,
    /// Set once the node is shutting down: nothing new is started.
    closing: AtomicBool,
    /// Keeps other copies of the app off this data. Let go when the node is dropped.
    _data_lock: std::fs::File,
}

/// A person is a profile key. Their first device uses its own key for that; a device linked
/// later is handed the key and signs itself a certificate with it.
struct Identity {
    profile: SecretKey,
    person: PersonId,
    cert: Option<DeviceCert>,
}

impl Identity {
    fn new(profile: SecretKey, device: DeviceId) -> Self {
        let person = PersonId::from_key(profile.public());
        let cert = (!person.is_device(&device)).then(|| DeviceCert::create(&profile, device));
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
    /// Requests, answers and room logs on their way to it. Bounded: a device that does
    /// not read is not buffered for without end.
    tx: mpsc::Sender<LinkMsg>,
    /// Asks the writer to send how things stand here (`ProfileState`), built when it is
    /// sent: any number of changes in between cost one message.
    stale: Arc<Notify>,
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
    Via(DeviceId),
}

/// Everything about our own voice, behind one lock so that where we are, what we are
/// showing and who is watching cannot disagree.
#[derive(Default)]
struct MyVoice {
    at: Option<(RoomId, ChannelId)>,
    muted: bool,
    /// Counts up for as long as the app runs, across channels: a listener tells a frame
    /// from the past by it.
    seq: u32,
    /// What we are showing of our screen to the channel.
    showing: Option<Showing>,
    sessions: u64,
    /// Who is watching it, by device.
    viewers: HashMap<DeviceId, Viewer>,
}

impl MyVoice {
    fn title(&self) -> Option<String> {
        self.showing.as_ref().map(|s| s.title.clone())
    }

    fn channel_in(&self, room: &RoomId) -> Option<ChannelId> {
        self.at
            .filter(|(r, _)| r == room)
            .map(|(_, channel)| channel)
    }
}

struct Room {
    id: RoomId,
    /// Present only on the device the room was made on, which is also the one that takes
    /// its join requests.
    secret: Option<SecretKey>,
    /// The same key, handed over by another device of the owner.
    key_copy: OnceLock<SecretKey>,
    /// Join requests waiting on the owner's other devices, as each last described them.
    remote_requests: Mutex<HashMap<DeviceId, Vec<JoinAsk>>>,
    /// On the device the room was made on: another device took its join requests for a
    /// while, so the room's address may be pointing there.
    stood_in: AtomicBool,
    /// Room events seen that differ from the one held under the same number.
    conflicts_seen: Mutex<HashSet<[u8; 64]>>,
    /// Pairs of such events whose contents still have to be said again (`OwnerCmd::Heal`).
    /// Kept on disk too (`heal:<room>`), until an owner's device has done it.
    heals: Mutex<Vec<(SignedEvent, SignedEvent)>>,
    /// Held while an owner's action is checked and signed, so that two cannot both pass
    /// a check that only one of them should (the last free place, say).
    owner_lock: Mutex<()>,
    /// How many room-key events there are and a digest of them, while that is known.
    digest: Mutex<Option<(u64, [u8; 32])>>,
    /// When the room log was last sent to each of the owner's other devices.
    log_sent: Mutex<HashMap<DeviceId, Instant>>,
    state: Mutex<RoomState>,
    peers: Mutex<HashMap<DeviceId, Peer>>,
    dialing: Mutex<HashSet<DeviceId>>,
    dial_backoff: Mutex<Backoff>,
    /// What each device may send us and have from us here (`limits::Budget`).
    budgets: Mutex<HashMap<DeviceId, Arc<Budget>>>,
    /// Authors whose next event this version cannot read. Nobody is asked for more of
    /// theirs until the app is restarted, which is what an update does.
    stalled: Mutex<HashSet<Author>>,
    /// The most a member has said it holds of what this device wrote, and when. While
    /// that is more than we hold, we have lost some of our own log (a restored backup)
    /// and must have it back before writing, or we would use its numbers twice.
    own_claim: Mutex<HashMap<DeviceId, (u64, Instant)>>,
    /// Whether the room's dial and image loops are running.
    on_network: AtomicBool,
    /// Joined afresh and not yet heard from any member what it holds: the same danger.
    fresh: AtomicBool,
    /// When the room was opened, if it was joined afresh then: for a while after it has
    /// a whole history to fetch.
    new_since: Option<Instant>,
    /// Devices told of their removal lately, so that it is not said at every knock.
    told_removed: Mutex<HashMap<DeviceId, Instant>>,
    /// Open join requests still connected and waiting for the owner's decision.
    waiters: Mutex<HashMap<DeviceId, Vec<mpsc::UnboundedSender<JoinReply>>>>,
    tasks: Mutex<Vec<AbortHandle>>,
    /// The room has been left or the node is stopping: nothing may be written to it or
    /// connected for it any more, whatever task is still on its way out.
    closed: AtomicBool,
    /// The room's own endpoint, which takes join requests: on the device the room was made
    /// on, or on another of the owner's while that one cannot be reached.
    router: Mutex<Option<Router>>,
    poke: Notify,
    /// Wakes the task that fetches missing images.
    blob_poke: Notify,
    /// Serialises local writes so two of them cannot take the same sequence number.
    append: Mutex<()>,
    /// Voice presence heard through other members rather than from the device itself.
    voice_seen: Mutex<HashMap<DeviceId, Seen>>,
    /// Data saver: connected until then even if not being looked at, and when it last was.
    awake_until: Mutex<Instant>,
    last_awake: Mutex<Option<Instant>>,
    /// The replaceable part of the invite code: for the owner the one a joiner must show,
    /// for anyone else the one they came in with.
    invite: Mutex<Option<InviteToken>>,
    /// Owner only: whether strangers may ask to join, and who has been told no.
    accepting: AtomicBool,
    declined: Mutex<HashSet<Asker>>,
}

impl Room {
    /// The room key, if this device has it by either route.
    fn signing_key(&self) -> Option<&SecretKey> {
        self.secret.as_ref().or_else(|| self.key_copy.get())
    }

    /// Everyone waiting to be let in: who asked this device, then who asked the owner's
    /// others.
    fn waiting(&self, st: &RoomState) -> Vec<JoinAsk> {
        let mut all: Vec<JoinAsk> = st.join_requests.clone();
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
    budget: Arc<Budget>,
    /// What it is known to hold, from what it told us and what it sent us: events it
    /// has are not passed on to it.
    known: HashMap<Author, u64>,
    /// It has been removed and is about to be hung up on: it gets nothing more.
    revoked: bool,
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The ignored people and the changed volumes of the settings, as IDs.
fn settings_index(settings: &Settings) -> (HashSet<PersonId>, HashMap<PersonId, f32>) {
    let ignored = settings
        .ignored
        .iter()
        .filter_map(|id| id.parse().ok())
        .collect();
    let volumes = settings
        .volumes
        .iter()
        .filter_map(|(id, v)| Some((id.parse().ok()?, *v as f32 / 100.0)))
        .collect();
    (ignored, volumes)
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
        let data_lock = claim_data_dir(&config.data_dir)?;
        let mut store = Store::open(&config.data_dir.join(DB_FILE))?;
        if let Some(row) = store.vault_row()? {
            let password = config
                .password
                .clone()
                .ok_or_else(|| Code::Locked.error("the password is needed"))?;
            // Slow on purpose, so not on a thread that other tasks are waiting for.
            let key = tokio::task::spawn_blocking(move || open_vault(&row, &password)).await??;
            store.adopt_vault(key);
        }
        let secret = match store.secret_get(keys::SECRET)? {
            Some(bytes) => SecretKey::from_bytes(&bytes.0),
            None => {
                let key = SecretKey::generate();
                store.secret_set(keys::SECRET, &key.to_bytes())?;
                key
            }
        };
        let name = store
            .kv_get(keys::NAME)?
            .and_then(|b| String::from_utf8(b).ok());
        let name_ts = match store.kv_get(keys::NAME_TS)? {
            Some(_) => store.kv_u64(keys::NAME_TS)?,
            // A name from before names carried a time still beats having none.
            None => name.is_some() as u64,
        };
        let profile = match store.secret_get(keys::PROFILE)? {
            Some(bytes) => SecretKey::from_bytes(&bytes.0),
            None => secret.clone(),
        };
        let rows = store.rooms()?;
        // Rooms from before devices could be linked: anything decided since outranks them.
        let listed: HashSet<RoomId> = store.profile_rooms()?.iter().map(|r| r.0).collect();
        for row in rows.iter().filter(|r| !listed.contains(&r.id)) {
            store.put_profile_room(&row.id, true, 1)?;
        }
        let known_siblings: HashSet<DeviceId> = store.siblings()?.into_iter().collect();
        let blob_dir = config.data_dir.join("images");
        std::fs::create_dir_all(&blob_dir)?;
        let fallback = Settings {
            data_saver: config.data_saver,
            ..Settings::default()
        };
        let settings = match store.kv_get(keys::SETTINGS)? {
            Some(bytes) => Settings::from_stored(&bytes, fallback),
            None => fallback,
        };
        let (ignored, volumes) = settings_index(&settings);

        let endpoint = bind_endpoint(&config.net, secret.clone()).await?;
        let (ui, _) = broadcast::channel(1024);
        let (voice_tx, voice_rx) = mpsc::channel(256);
        let inner = Arc::new(Inner {
            me: DeviceId::from_key(secret.public()),
            identity: Mutex::new(Identity::new(profile, DeviceId::from_key(secret.public()))),
            blob_dir,
            name_ts: AtomicU64::new(name_ts),
            known_siblings: Mutex::new(known_siblings),
            sibling_hints: Mutex::new(HashSet::new()),
            siblings: Mutex::new(HashMap::new()),
            sibling_dialing: Mutex::new(HashSet::new()),
            sibling_backoff: Mutex::default(),
            profile_poke: Notify::new(),
            link_offer: Mutex::new(None),
            name_changed: Notify::new(),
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
            demand: watch::channel(StreamDemand::default()).0,
            conn_ids: AtomicU64::new(1),
            settings: Mutex::new(settings),
            settings_write: Mutex::new(()),
            ignored: Mutex::new(ignored),
            volumes: Mutex::new(volumes),
            focus: Mutex::new(None),
            send_limit: Mutex::new(Bucket::new(10.0, 1.0)),
            rename_limit: Mutex::new(Bucket::new(3.0, 1.0 / 20.0)),
            image_budget: Mutex::new(HashMap::new()),
            handshakes: Arc::default(),
            closing: AtomicBool::new(false),
            _data_lock: data_lock,
        });
        let router = Router::builder(endpoint)
            .accept(ALPN_PEER, PeerProto(Arc::downgrade(&inner)))
            .accept(ALPN_LINK, LinkProto(Arc::downgrade(&inner)))
            .spawn();
        let _ = inner.router.set(router);

        inner.reconcile_blobs();
        inner.vet_blobs();
        for row in rows {
            let id = row.id;
            if let Err(err) = inner.load_room(row).await {
                warn!(room = %id.fmt_short(), "failed to load room: {err:#}");
            }
        }
        inner.spawn_task(inner.clone().profile_loop());
        inner.spawn_task(inner.clone().standby_loop());
        Ok(Node(inner))
    }

    /// Stops everything. The node is of no use afterwards.
    pub async fn shutdown(&self) {
        self.0.closing.store(true, Ordering::Relaxed);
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
        // Those waiting on the interface's events hear that there will be no more.
        let _ = self.0.ui.send(UiEvent::Closed);
    }

    /// This device's key.
    pub fn id(&self) -> DeviceId {
        self.0.me
    }

    /// The person this device belongs to: the same on all of their devices.
    pub fn person(&self) -> PersonId {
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

    /// Starts a task that is stopped when the node shuts down.
    fn spawn_task(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut tasks = lock(&self.tasks);
        tasks.retain(|t| !t.is_finished());
        tasks.push(tokio::spawn(task).abort_handle());
    }

    /// Tells the interface something. Nobody listening is not an error.
    fn emit(&self, event: UiEvent) {
        let _ = self.ui.send(event);
    }
}

impl Room {
    /// Starts a task that is stopped when the room is left or the node shuts down.
    fn spawn(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let mut tasks = lock(&self.tasks);
        tasks.retain(|t| !t.is_finished());
        tasks.push(tokio::spawn(task).abort_handle());
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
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
