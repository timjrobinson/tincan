# Tincan

Private, peer to peer chatrooms for small groups of friends (about ten people), with a
stripped-down Discord layout: chatrooms down the left, text and voice channels, a member list.
There is no server and no account. Everything runs over [iroh](https://iroh.computer) (QUIC
connections dialed by public key, with hole punching and relays).

The goal is a client anyone can install and use with their friends without configuring
anything. Prefer simple, robust designs sized for small private groups over anything built
for scale.

## Commands

```
cargo test                      # core + audio tests; needs no system packages
cargo clippy --all-targets      # keep this clean
cargo fmt --all                 # rustfmt.toml: width 100; CI refuses unformatted code
npm run build                   # type-check (tsc) and bundle the UI into dist/
npm run lint                    # ESLint, zero warnings; also refuses `title` and <select>
npm test                        # vitest: the interface's logic, and some components in jsdom
npm run tauri dev               # run the desktop app (starts vite on :1420)
npm run tauri build             # build installers

# Second identity on the same machine
TINCAN_DATA_DIR=/tmp/tincan-bob npm run tauri dev

# Same core + UI in a browser tab, no audio (run `npm run build` first)
cargo run -p tincan-dev -- --data-dir /tmp/alice --port 4711

# List the sound devices, open the default mic and speakers for 3 s and report packet counts
# (pass an output ID and an input ID from its list to open those instead)
cargo run -p tincan-audio --features device --example mic-check

# List the screens, say what is in full screen, then capture and encode the main screen for
# 3 s and report which encoder, frames and bit rate (arguments: a file for the H.264, lines,
# frames a second, seconds). TINCAN_SOFTWARE_ENCODER=1 keeps the graphics card out of it.
# Where it falls back to software it says why the card was passed over.
cargo run --release -p tincan-video --features device --example screen-check

# Debug logs from an end-to-end test (they are in crates/core/tests/, one file a subject)
TINCAN_TEST_LOG=1 cargo test -p tincan-core --test chat -- --nocapture
```

Linux system packages needed by the desktop app and the `device` audio feature:

```
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
    librsvg2-dev libxdo-dev libasound2-dev
```

`src-tauri` is a workspace member but not a default member, so plain `cargo build`/`cargo test`
skip it and work without those packages. Use `-p tincan` to build it directly. Opus is built
from bundled source by `audiopus_sys` (needs `cmake`), and OpenH264 by `openh264-sys2` (needs
a C++ compiler; with `nasm` on the path it gets its assembly, without it the encoder still
builds and is several times slower, so install `nasm` before judging speed).

## Layout

| Path | Crate | What |
| --- | --- | --- |
| `crates/core` | `tincan-core` | Identity, rooms, signed event log, sync, join approval, voice transport, storage, the command surface and the `Session` both shells run. No UI, no audio devices. |
| `crates/audio` | `tincan-audio` | Opus encode/decode with loss recovery, jitter buffer and mixer, resampler, and the voice session (when devices run, what is dropped on mute/switch/leave, who is speaking), all testable without a sound card. Microphone and speakers (cpal) behind the `device` feature. |
| `crates/video` | `tincan-video` | Showing a screen: BGRA to YUV with scaling, H.264 encoding (the graphics card's encoder where it has one that works, else OpenH264). Screen capture and full-screen game detection behind the `device` feature (X11, Windows). |
| `src-tauri` | `tincan` | Desktop shell (Tauri 2). One command for the whole core and one event, a handful of commands of its own (updates, sound devices, streams), plus the glue between core voice and audio devices, and between screen capture and the core. |
| `crates/devserver` | `tincan-dev` | Development shell: serves `dist/` and the same API over HTTP + server-sent events on localhost. No audio. |
| `src` | | The interface: React 19 + TypeScript + Vite. Hand-written CSS as CSS modules, no component library. |
| `site` | | The website: one static page with its own fonts (`site/fonts`, OFL), published to GitHub Pages by `.github/workflows/pages.yml`. |

Core (`crates/core/src`), lowest first; a file only uses those above it:

- `ids.rs`: the ID types. `RoomId`, `DeviceId` and `PersonId` are each a type of their own
  round a public key, as are `Author` (who signed an event: a device or the room) and
  `Asker` (an entry in the list of those turned away: a device or a person); `BlobHash`
  and `ChannelId` are plain aliases. One key can be two of these (a person's first device,
  a room as author of its own events), and every crossing is a named function here:
  `PersonId::of_first_device`, `PersonId::is_device`, `as_author`,
  `Author::is_room`/`device_in`/`as_device`, `as_asker`. No `From` between them: add a
  named function, with when it is right to use it, not a conversion. `from_key`/`key()`
  are for iroh (a connection's remote ID, dialing, signatures) and for database columns.
  Also hex, `parse_room`/`parse_device`/`parse_person`/`parse_hash`, `same_token`
  (constant-time compare). `error.rs`:
  `Code`, the few errors the interface acts on (`locked`, `bad_password`, `not_here`,
  `in_use`; everything else is `error`), carried inside `anyhow` and read back by `Code::of`.
- `event.rs`: `EventBody`, `SignedEvent`, `DeviceCert`, the size limits, `clean_name` and
  `clean_label` (what a name or title from someone else is cut down to).
- `wire/`: framing (`write_frame`, `read_frame`, `MAX_FRAME`) and one file a protocol
  (`peer.rs`, `join.rs`, `link.rs`), each with its messages and its decoders for older forms.
- `settings.rs`: `Settings`, `Policy`. `image.rs`: sniffing and header-reading of pictures.
- `state.rs`: `RoomState` and its reducer. `check` decides if an event is acceptable,
  `reduce` folds it in and returns `Effect`s in domain types (`Message`, `Image`,
  `Channel`), `fold` is `reduce` for rebuilding where effects are not wanted.
- `view.rs`: the JSON structs handed to the interface and `UiEvent`. Nothing below it knows
  about JSON.
- `store/`: SQLite (`tincan.db` in the data dir), one file a table family (`rooms`, `events`,
  `messages`, `blobs`, `requests`, `profile`), `schema.rs` (numbered migrations under
  `PRAGMA user_version`: only ever add a step), `keys.rs` (every `kv` key, and which are
  per room), `vault.rs` (the password). `Store::atomic` runs a closure in one transaction.
- `node/`: `Node`, the running client. `mod.rs` holds the structs (`Inner`, `Room`, `Peer`,
  `MyVoice`) and start/stop; then one file a concern: `log.rs` (appending, applying, sync),
  `room.rs` (create, join, leave, rebuild), `peer.rs` (the member connection), `blobs.rs`
  (pictures), `post.rs` (what a person sends), `join.rs` + `owner.rs` + `standby.rs` +
  `heal.rs` (the owner's side), `link.rs` + `profile.rs` (a person's devices), `voice.rs`,
  `screen.rs`, `settings.rs`, `limits.rs` (`Bucket`, per-device `Budget`, `Handshakes`,
  `Backoff`).
- `api.rs`: `Command`, a serde enum with one variant a command, and `dispatch(node, cmd,
  json_args) -> Result<Value, ApiError>`. `session.rs`: `Session`, which owns starting,
  the password and stopping, and `next_event`; both shells are thin wrappers round it.
- `tests/`: several clients in one process over loopback. `common/mod.rs` has the helpers
  (`Client`, `node`, `join`, `eventually`, `settled`); `chat.rs`, `images.rs`, `devices.rs`,
  `limits.rs`, `password.rs`, `screen.rs` the cases.

How a write happens, which is the thing to understand before touching `node/`:

- Everything that changes a room goes through `apply_batch` (`node/log.rs`), whether it
  came from a peer or was written here. For the whole batch, in **one database
  transaction**: `check`, insert the event, `reduce`, write what the effects ask for
  (messages, picture rows, trims), and save the room row. Only after it commits are the
  interface told and the events forwarded (`after_commit`). If the transaction fails the
  in-memory state is rebuilt from disk (`replay`), so memory never runs ahead of the disk.
  Never write to the store for a room event anywhere else.
- The `messages` and `room_blobs` tables are a projection of the log. `PROJECTION`
  (`node/room.rs`) is its version: raise it when what `reduce` emits changes, and every
  room is rebuilt from its events at the next start.
- Local writes take `Room.append` (own log) or `Room.owner_lock` (room-key log) so two
  cannot take the same sequence number; a multi-event owner action (removing a person with
  three devices) is one `append_room_many`, all or nothing.
- `Node`'s public methods take typed IDs, and the compiler tells them apart: `approve_join`
  and `deny_join` take the `DeviceId` that asked, `remove_member`, `set_volume` and
  `set_ignored` a `PersonId`. Strings are parsed once, in `api.rs`, as the kind the command
  means.
- Background work is started with `Inner::spawn_task` or `Room::spawn`, so shutdown and
  leaving a room can stop and wait for it. Do not use bare `tokio::spawn` in `node/`.

UI (`src/`), each folder importing only from those before it (`layout.test.ts` holds this,
and that there are no import cycles): `api/` (`core.ts` transport and `ApiError`, `core.gen.ts` the core's types, written from
the Rust structs by a test in `crates/core/src/view.rs` that fails when the file is stale
(`TINCAN_WRITE_TYPES=1 cargo test -p tincan-core --lib types_for` writes it), `types.ts` what the shells add,
`shell.ts` Tauri-only commands), `state/` (`app.ts` builds the store from injected
transport, clock and storage; `threads.ts` and `unread.ts` are pure; `history.ts` loads
pages; `index.ts` is the singleton the components use, with `useStore(selector, equal?)`),
`ui/` (`Icon`, `Avatar`, `KeyArt` alone and frozen, `Who`, `Modal`, `Picker`, `Tips`,
`Volume`, `hooks.ts`, `classes.ts`, `testing.ts` for component tests), `stream/` (`player.ts`, `h264.ts`, `Stage.tsx`), `chat/` (with `window.ts`, the pure arithmetic of which messages are drawn, and
`strip.ts`, which cuts metadata out of pictures), `sidebar/`,
`members/`, `dialogs/` (one file a dialog, `settings/` one a section), `app/` (`Boot`,
`Lock`, `App`, `Shell`, `Rail`, `Welcome`), `styles/` (only what is global: `tokens.css`, where every colour is a variable, and
`base.css`, elements and the shared controls; each folder's own rules are
`<folder>/<folder>.module.css`, imported in order by `main.tsx`; elements get their classes
through the folder's `c()` (`classes.ts`), which keeps the plain name in the page beside the
scoped one, and a rule about another folder's element names it with `:global(.name)`), `limits.ts` (the mirrored `MAX_TEXT_LEN`, `MAX_NAME_LEN` and
picture limits).

## How it works

### Keys

- Each device has one iroh key, generated on first launch and stored in the database. It is
  the device's endpoint ID and the author of everything the device writes.
- A **person** is a profile key. For their first device that is the device's own key, so a
  person with one device is exactly what a user was in 0.1. A device linked later is handed
  the profile secret and signs itself a `DeviceCert` with it. The person's ID (the profile
  public key) is what the UI shows, names and key pictures included; the profile is otherwise
  just a display name.
- Each chatroom is another keypair, generated by its creator (the **owner**). The public key is
  the room ID and also the **invite code** (64 hex characters). Only the owner has the secret.
  The owner can replace the code (`reset_invite`): it is then the room ID plus an 8-byte token
  (80 hex characters), a join request has to carry the token, and the bare ID stops working.
  The token is local to the owner (`kv` key `invite:<room>`), not in the log, so other members
  only know the code they came in with.
- The owner's other devices are given a copy of the room key over the link protocol
  (`Room.key_copy`, `kv` key `roomkey:<room>`). `Room.secret` stays what it was: set only on
  the device the room was made on, which is the one that decides the invite token and
  whether requests are taken, and ignores a "left" marker for the room.
- The owner's app runs a second iroh endpoint per owned room, under the room key, accepting
  only the join protocol. So people can only ask to join while a device of the owner is
  online: normally the one the room was made on, and another holding the key while that one
  cannot be reached (`standby_loop`).

### Events

Everything durable in a room is a `SignedEvent { author, seq, payload, sig }`; `author` is an
`Author`: a device, or the room itself for the events only the owner writes. The signature
covers a domain tag, the room ID, author, seq and payload. Each author numbers their own events
from 0 with no gaps, which lets two peers describe everything they have as a short list of
`(author, next_seq)` counters.

Event bodies (`EventBody`, postcard-encoded, **positional: only ever append variants**):

- Signed by the **room key** (owner only): `RoomMeta`, `Channel` (create/rename), `Admit`,
  `Remove { member, upto }`, `AdmitDevice { device, person, name }`.
- Signed by a **member**: `Message`, `Profile` (rename), `Image`, `ImageV2` (an `Image` that
  carries a preview of at most `MAX_THUMB_BYTES`; sent whenever the UI supplied one), `Cert`
  (a linked device's `DeviceCert`, the first thing it writes: `append_own_at` sees to that).

An `Admit` or `AdmitDevice` event is a device's proof of membership: anyone can verify it
against the room ID. Join/removal notices in the first text channel are derived from them and
from `Remove`, once per person rather than per device.

`AdmitDevice` is only the owner's word for whose device it is, and an owner could admit a
device of their own under a member's name. So a device speaks for its person
(`RoomState.person_of`: message author, renames, `mine`) only once it is `proven`: it is the
person's own key, or has posted a `Cert` signed with it. Until then what it writes is
attributed to the device itself. Grouping, counting, removing and ignoring go by the claim
(`claimed_of`, `Member.person`). A device admitted before 0.4 posts its certificate when it
next starts; its earlier messages show under the device for anyone who syncs afresh.

Membership, sequence numbers, removal and connections are all **per device**
(`RoomState.members`). What people see is **per person**: `Member.person` groups devices,
`RoomState.names` holds one name per person, and message views carry the person as `author`.
A `Profile` event from any device renames the person; the greatest `(ts, author, seq)` wins so
the result does not depend on arrival order, and the writer stamps a rename later than the one
it replaces. Removing a person appends one `Remove` per device.

Version 0.1 cannot decode `Image` and `AdmitDevice`, 0.2 cannot decode `ImageV2`, and 0.3
cannot decode `Cert` (so it stops following linked devices that run 0.4). Each
rejects those events, which stalls that author's log for it until it updates. Old and new
still connect.

`Remove.upto` is the first sequence number of the removed member's own log that no longer
counts; peers trim anything at or beyond it so everyone ends with the same log. A member who is
let back in resumes at that number, and must first recover their own earlier events from peers
(`min_seq`) before they can write. While catching up they replay their own old removal; it is
ignored because it is older than their current admission. This was a real bug once: keep the
re-admission case in `tests/chat.rs` passing.

Normally `upto` is the owner's head for that member. "Remove and delete" (`remove_member` with
`purge`) sets it to 0 instead, which deletes everything they wrote for everyone, their pictures
included (`sweep_blobs`); the core then emits `resync` so the UI reloads.

Events that are validly signed and authorised are always stored, even if they make no sense
(e.g. a message to an unknown channel), because rejecting one would block that author's log.

### Protocols

Three ALPNs, all length-prefixed postcard frames on one bidirectional stream.

`tincan/join/1`, joiner to the room's endpoint:
1. Joiner sends `JoinRequest { name, cert, token }` (the last two optional).
2. Owner replies `Info { room_name }` and records the request (persisted, shown in the UI).
3. On approval the owner appends an `Admit` event and replies `Approved { admit, owner,
   room_name }`; on refusal `Denied`. If the joiner has disconnected they get the answer on
   their next retry (they retry every few seconds while pending).

   A request is turned away with `Denied`, without the owner seeing it, if the requester or
   person was declined before (table `join_declined`, cleared by `forget_declined`; it holds the device that asked
   and the person it named, both, so `RoomView.declined` counts a declined linked device
   twice), if the
   room is not taking requests (`set_accepting`), or if the room has an invite token and the
   request does not carry it. A linked device with a certificate but no token gets no answer
   instead and keeps trying: it learnt of the room from a sibling and gets in once the person
   has. A request whose sender has not asked for a week is dropped.

   A request may carry a `DeviceCert`. If the person it names already has a device in the
   room, the owner's app admits the new device at once with `AdmitDevice`, without asking.
   Otherwise it waits like any request, and approving it also approves any other waiting
   device of the same person. (`JoinRequest::decode` still reads the 0.1 and 0.2 forms.)

`tincan/peer/1`, member to member, one connection per (room, peer):
1. Each side sends `Hello { room, admit }` and checks the other's admission (signed by the
   room, for the connecting endpoint ID, and not known to have been revoked since).
2. Each sends `Have { heads }`; the other answers with `Events` batches for what is missing,
   room-key events first since they make the rest acceptable.
3. New events are forwarded to every connected member except the source. A gap triggers a
   fresh `Have`; all peers also exchange `Have` about once a minute.
4. `Voice { channel, muted }` announces voice presence. Never stored or forwarded.
5. Voice audio is QUIC datagrams on the same connection: `[tag=1][seq u32 le][opus frame]`,
   sent to peers whose announced voice channel matches ours.
6. Datagrams with tag 2 carry a `VoiceNote`: a device's voice state, signed by it, which
   members pass on to each other. Only used in a room too big to be a full mesh (below).
   Version 0.2 ignores them. This is the way to add anything to the peer protocol without
   breaking old clients: a new `PeerMsg` variant makes them drop the connection.

7. Showing a screen. `PeerMsg::Voice` carries a third field, `stream`: the title of what
   the sender is showing to its voice channel, or nothing. 0.4 reads the longer message
   (it ignores the tail) and `PeerMsg::decode` reads 0.4's. To watch, a peer in the same
   voice channel opens another bidirectional stream on the connection and sends one frame
   holding `WATCH_REQUEST` (told apart from a `BlobRequest` by not being 32 bytes; this
   stream does not take one of the image slots). The answer is `WatchReply`, then encoded
   video until either side closes: `[len u32][flags u8][ts u64, microseconds][bytes]` a
   frame, H.264 in Annex B form, flag 1 on key frames. It is a reliable stream on purpose:
   a lost frame would spoil every one after it anyway. A frame is at most
   `MAX_VIDEO_FRAME` (2 MiB). Each viewer has a queue of `VIEWER_QUEUE` frames
   (`ViewerQueue`); one who falls behind has it emptied and is sent
   nothing until the next key frame, which `StreamDemand.key` going up asks the shell for.
   `StreamDemand.viewers` tells the shell whether to capture at all. Up to `MAX_VIEWERS`,
   each sent its own copy. Leaving or changing the voice channel ends the stream.

8. Images: the log holds only `Image { hash, size, .. }` (BLAKE3). To get the bytes a peer
   opens another bidirectional stream on the same connection, sends `BlobRequest`, and reads
   a `BlobReply` frame followed by the raw bytes to the end of the stream. `blob_loop` (one
   task per joined room) fetches whatever `room_blobs` lists as missing, from any connected
   peer, when an image event or a new connection wakes it. Bytes are checked against the hash
   and size, sniffed for type (`image_mime`: PNG, JPEG, GIF, WebP only) and stored as files in
   `images/` in the data dir. A peer only serves images the room's log refers to, and only
   where it posted them itself or got them from a member of that room (`servable`): a
   picture already on disk from another chatroom is shown but not handed out, or whoever
   knew only its hash could have the picture by posting the hash. One peer at a time is
   asked, and one slower than `BLOB_SLOWEST` is given up on for that picture.

`tincan/link/1`, between devices of one person, on the device's main endpoint:
- Linking: an existing device makes a one-time code (`link_start`: its endpoint ID plus a
  16-byte token, 96 hex characters, ten minutes, shown as text and QR). The code is
  compared in constant time and withdrawn after `MAX_BAD_CLAIMS` wrong tries; when it is
  used the device that showed it emits `link_done`. The new device sends
  `Claim { token }` and gets `Grant { profile }`, the profile secret. It may have no rooms.
  Either device can be the first: phone then PC works the same as PC then phone.
- Staying in step: devices keep a connection to each other (`profile_loop`), open with
  `Hello { cert }`, and exchange `State`: the name with its timestamp, the set of devices, and
  a last-writer-wins list of `(room, joined, ts)` (table `profile_rooms`). A room new to a
  device is joined (with its certificate); a tombstone makes it leave. The device a room
  was made on ignores tombstones for it and re-asserts the room, so leaving on a phone cannot
  delete a chatroom its PC owns (a device with only a copy of the key does leave). Devices also learn of each other from room state.
- Owner actions from any device: approving, declining, removing and adding a channel go
  through `owner_do`. Room events are one numbered sequence with nothing to detect two
  different events at one number, so two devices signing at once would leave members with
  different rooms, silently. `owner_route` therefore picks one signer among the devices
  that can see each other: the device the room was made on, else the smallest ID holding
  the key; the others send it `Do` and wait for `Done`. A device signs with its copy only
  when it sees nobody better placed.
- Two devices out of touch that both act still sign two events with one number. Repair
  (`room_dup`, `heal_local`): a room event arriving under a number we hold a different one
  for is checked, passed on once, and the one with the smaller signature is kept in the
  store by everyone (the state is not rebuilt). A device with the key then has the signer
  append both bodies again as new events (`OwnerCmd::Heal`, kept in `kv` `heal:<room>` until
  done, skipped for a body already repeated since), so members who acted on either have
  acted on both, last and in the same order. The owner's devices find such a difference
  even when nothing new arrives, by comparing a digest of their room logs in `State`
  (`logs`) and sending each other the log (`RoomLog`) when it differs. Known gaps: a member
  offline throughout keeps its own event under that number (same effects, different log);
  a `Remove` said again after the person was let back in removes them again; 0.3 members
  get the repeats but never swap the event.
- For that, `State` also carries: the keys of the person's own rooms; the join requests
  each device has been asked (`Room.remote_requests`; a view shows its own and the others',
  `Room.waiting`); from the device a room was made on, its invite token and whether it takes
  requests (`gates`); who was turned away, with when, and when that list was last emptied
  (`declined`), so every device turns the same people away; and the rooms a device is
  `hosting`. A request answered on one device is settled on the one holding it when the
  admission arrives in the log (`settle_admitted`) or the refusal in a `State`.
- Standing in: a device with a key copy opens the room's join endpoint when, by the same
  order as for signing, it is the best placed device it can see, the room is awake (data
  saver), and that has held for `STANDBY_GRACE`. It closes it when a better one shows up.
  Two endpoints under one key for a moment are unavoidable then, and the room's address
  was last announced by the stand-in, so the device the room was made on reopens its
  endpoint once no connected device reports `hosting` it (`Room.stood_in`). With n0's
  address lookup how fast joiners follow such a handover is untested.
- 0.3 reads the longer `State` (postcard ignores trailing bytes) and `LinkMsg::decode`
  reads 0.3's. `Do` and `Done` would make 0.3 drop the connection, so they are only sent to
  a device whose `State` came in the new form (`Sibling.modern`).

Every member dials every other active member (plus the owner as bootstrap). If both dial at
once, both keep the connection opened by the smaller endpoint ID.

That holds up to `Policy.peers_want` other devices (12; 3 with data saver). In a bigger room
each device dials that many, picked at random, and accepts up to `peers_max`; events reach
the rest by being forwarded. A device that is full drops its longest-held connection for a
newcomer (`make_room_for`), because someone who has just joined knows only the owner. Voice
still goes directly: who is in which channel spreads by `VoiceNote`, and devices in the same
channel dial each other whatever the limit.

### Limits

A validly signed event can never be rejected for being too much: that would stall its
author's log and leave peers with different logs. So limits are of three kinds only: the
sender's own client refuses (`may_post`: 10 messages, then one a second; renames likewise);
the receiver slows down, declines to fetch or hides; or the owner removes.

- Each member connection has token buckets (`Bucket`) for sync requests, voice-state
  changes and voice frames, and each device has one budget per room for events and bytes
  received (`Budget`, in `Room.budgets`), so reconnecting or sending through several peers
  does not buy a fresh allowance. Over budget the reader sleeps for as long as the debt
  takes, so the excess waits in the sender's QUIC buffers. Events: 20,000 at once, then
  200 a second; one we already hold costs a tenth.
- A device new to a room asks the first member it reaches for the history and the others
  a few seconds later (`FIRST_HAVE_STAGGER`), so that it is not sent the whole of it by
  everyone at once. How long a very large history (100,000 events) takes to arrive has
  not been measured.
- Catching a peer up is one task per connection (`sync_loop`), feeding a 2-slot queue;
  new events go through a bounded queue of their own and a peer that overflows it is
  disconnected. Frames are cut by bytes (`BATCH_BYTES`), not only by count.
- A device does not write while a member says it holds more of that device's log than the
  device itself has (`own_claim`: it would reuse a number). So that nobody can stop
  another writing by saying so over and over, a claim holds for `OWN_CLAIM_TTL` from when
  that member first made it and the member is not heard on it again for ten minutes.
- Images are fetched unasked only if within `auto_image_bytes`, newer than `auto_image_age`
  and within the poster's daily allowance; otherwise the `room_blobs` row is `held` and the
  UI shows the preview with a button (`fetch_image`). `get_image` and `send_image` refuse
  anything over `MAX_IMAGE_PIXELS` (`image_dimensions` reads headers; it fails closed). The
  image store is capped (`trim_cache`, oldest first; evicted images become `held`).
  Serving images is limited per peer in parallelism and bytes.
- Ignoring a person (`Settings.ignored`) drops their events on receipt and reports their
  heads as `u64::MAX` so peers send nothing; un-ignoring sends a normal `Have` and catches up.
  Their voice frames are dropped. An ignoring device does not forward their events either.
- Connections that have not finished their handshake are counted (`begin_handshake`): 64 in
  all, 4 per remote endpoint, on all three protocols.
- Settings (`Settings`, JSON in `kv`, this device only) and the limits derived from them
  (`Settings::policy`) are in `settings.rs`. Data saver is on by default where
  `Config.data_saver` is set (phones). With it on, a room is only connected while it has
  the UI's focus (`set_focus`) or we are in voice there, plus five minutes after, plus 45
  seconds every quarter of an hour (`awake`, top of `dial_loop`).

### Voice

Mono, 48 kHz, 20 ms Opus frames at 32 kbit/s with FEC and DTX (silence is not sent). The mesh
is full: each speaker sends to every listener, each listener decodes per peer through a small
jitter buffer (60 ms cushion, 240 ms cap) and mixes with a soft limiter, the 8 most recently
loud at most. A hole of up to four packets is filled: the last missing frame from the copy
the next packet carries (`Decoder::recover`), the others concealed. A packet from the past
is dropped unless the speaker started counting again (a second without packets, 500 behind,
or three stale packets in a row), which is what a restart looks like; the core no longer
starts the count again on rejoining. There is no echo cancellation.

`tincan_audio::session` owns the lifecycle and `src-tauri/src/voice.rs` only feeds it:
`Handle::voice` with where the core says we are, `devices` when Settings change, `packet`
for each voice packet, `stop` on exit. The devices are open only while in a voice channel.
Packets that arrive outside one are dropped; changing channel clears the mixer and flushes
both directions; while muted nothing is encoded and nothing recorded while muted is sent
after. Who is speaking is emitted on change, checked every 100 ms during a call only.
`Session` runs against a `Backend`, so all of this is tested with fake devices.

`device.rs` (cpal 0.18) gives each direction its own thread (`tincan-speakers`,
`tincan-mic`) and a lock-free queue (`ring.rs`): the sound card's callbacks only move
samples and wake the thread, never lock or allocate. The speaker thread keeps about 15 ms
ready beyond what the card asks for. The microphone queue is bounded: more than 200 ms
waiting is thrown away, not sent late. A microphone with more than two inputs is not
averaged; the input that carries sound is followed (`downmix.rs`). Going down in rate the
resampler low-passes first.

The output and microphone can be chosen in Settings (`Settings.audio_out`, `audio_in`: device
IDs as `tincan_audio::devices()` lists them, empty for the system default; the core only
stores them). Changing one mid-call restarts the devices. A chosen device that is gone falls
back to the default, also when it is unplugged mid-call (reported once through
`audio_error`); a device that cannot be opened is tried again every five seconds
(`supervise.rs`). Buffer underruns and the like are not reported. On Linux cpal is built
with its `pulseaudio` feature (pure Rust, no system package) and prefers that host whenever
a PipeWire or PulseAudio socket exists, because ALSA alone shows a sound server as a single
"default" device. Through that host `low_latency` asks for a 10 ms buffer: the server's own
default is a second or two. Speakers and microphone open at the same time, so a microphone
that takes two seconds to wake does not delay hearing others. The device layer's handling
of cpal errors and of a device lost mid-call has only been compiled, never provoked.

### Showing a screen

`Node::stream_start(title)` only announces, and returns a session number that
`stream_send` and `stream_stop` must name (so a frame or a stop from a stream that was
replaced does nothing). The shell (`src-tauri/src/stream.rs`) runs a
`tincan_video::Stream`: a thread (`stream/mod.rs`) that reads the screen (`capture`,
behind `trait Screen`), converts and scales (`Converter`: BT.709 limited range; halving,
then bilinear, on a pool of threads kept between pictures), encodes (`encode::Encoder`) and
hands each frame to `Node::stream_send`. It holds the screen, and an encoder, only while
`StreamDemand.viewers` is above zero. `stream/pace.rs` decides when pictures are due, when
the stream is behind (`LATE_ENOUGH`) and when a key frame may be made (one when `key`
changes, at most every `KEY_GAP`); it reads no clock, so it is tested.

- Errors are `tincan_video::Error`: `Capture` (the same screen is reopened by its id, and
  the stream gives up at the fifth failure without a good second between; it is never
  swapped for another screen), `Encoder { hardware }` (a card that fails mid-stream is
  replaced by software once, at software's size if the size was left open), `Unsupported`
  (gives up at once). A panic on the thread is reported like any failure.
  `Stream::encoding()` says what is encoding and why the card was passed over;
  `stream_info` returns it as `encoding`.
- The shell numbers every start and stop (`Live::turn`). A start announces only if its
  number is still the latest and we are still in the voice channel it was asked in, under
  the lock that also installs the stream. Its calls to the core are `announce`, `feed` and
  `withdraw`, next to each other at the top of the file.
- `encode::Encoder` is the one place that checks sizes, overlaps (`set_overlapped`; turning
  it off returns the picture still held) and refuses to go on after an error. NVENC,
  VA-API, AMF and OpenH264 are each a `Backend` (`submit`, `collect`). `encode/select.rs`
  tries the cards in order and keeps each one's reason for `describe()`. What it finds
  stands until the program is started again, except a failure that may pass (the card out
  of memory, all its encoder sessions taken, busy: `Problem::passing`, decided from the
  NVENC status or CUDA code in `nvenc/mod.rs`), which is tried again when a stream starts
  a minute or more later (`AGAIN`); so `hardware()` can turn from no to yes while running.
  Never provoked on a real card. H.264 either way,
  no periodic key frames, at `bitrate_for`: about 6 Mbit/s for 1080p at 60, 9 for 1440p,
  17 for 4K. `TINCAN_SOFTWARE_ENCODER` set to anything forces software.
- On an NVIDIA card: NVENC (`encode/nvenc/`), on Linux and Windows. Nothing is linked: the
  driver's `libnvidia-encode` and `libcuda` (`nvEncodeAPI64.dll`, `nvcuda.dll`) are
  opened when first wanted, and the card is reached through a CUDA context, the one way
  that is the same on both systems. Interface version 12.0, so drivers from late 2022.
  High profile, constant bit rate, the card's low-latency tuning. `encode/nvenc/sys.rs`
  is generated (below). A screen sent at its own size goes to the card as BGRA and the card
  converts it (`encode_bgra`; a test holds its colours to `Converter`'s); only a scaled
  one is converted here first, and that scaling then costs more than everything else.
- On an AMD card: VA-API on Linux (`encode/vaapi/`, Mesa's
  `radeonsi`; `libva` and `libva-drm` opened when first wanted, the card found by
  trying `/dev/dri/renderD*`), AMD's AMF on Windows (`encode/amf/`, `amfrt64.dll` from the
  driver, a Direct3D 11 context). Tried only when there is no NVIDIA encoder. Both take
  the picture as `Planes` (copied in as NV12), never as BGRA (`Encoder::takes_bgra`), so
  the conversion stays on the processor. **Neither has ever run: there was no AMD card
  to run them on.** That is what `encode/probe.rs` is for: the first
  time such an encoder is asked about, it encodes fourteen small moving pictures on a
  thread of its own (a hang or a panic counts as failing), with a second key frame asked for at the fifth and part
  of it overlapped, and our decoder has to give the same pictures back; anything else and
  the computer encodes in software, and `encode::describe` (printed by `screen-check`) says
  what went wrong. A note is left in the data folder (`encoder-check`, via
  `encode::keep_verdicts`, which the shell calls with the app's data dir and version)
  before the check and removed after, so an encoder that took the whole program down is
  left alone until the next version. NVENC is not put through the check, but the driver is
  first called between the same notes (`probe::noted`, name `nvenc`; about 10 ms around a
  half-second start, and nothing is written on a computer without the driver's
  libraries), so a driver that crashes the app when NVENC is opened does so once; the
  price is that the app being killed in that half second also leaves NVENC off until the
  next version. VA-API tries every `/dev/dri/renderD*` node this way
  and uses the first that passes.
  It cannot catch what only shows at full size or after minutes, nor how fast the card is.
- VA-API hands the stream's bookkeeping to its caller, so `vaapi/mod.rs` does what
  FFmpeg does: per picture a sequence (key frames only), picture and slice parameter
  buffer, the picture before as the one reference (two surfaces by turns), constant bit
  rate without filler. Older Mesa (23 was read) writes the headers itself and refuses
  a configuration that offers them; newer Mesa (25 was read) and Intel's driver must be
  given them, and Mesa reads its settings out of them. So `headers.rs` writes the SPS, PPS and slice
  header, and they are sent exactly where `VAConfigAttribEncPackedHeaders` says they are
  taken. They were checked with FFmpeg's `trace_headers` filter, not by a driver.
  Picture order type 2, 16-bit frame numbers, and a key frame forced every 32768
  pictures so that no counter wraps (an old Mesa keeps its own, 5 bits wide). VA-API is
  also how Intel's encoder is reached, so an Intel card that passes the check is used
  too; that was not the aim and is as untried.
- AMF is driven as FFmpeg drives it, through the C form of its interfaces: low-latency
  usage, constant bit rate, `IDRPeriod` 0 (which is also what allows a key frame to be
  forced), pictures in host-memory NV12 surfaces, `QueryOutput` asked until it answers.
- The card takes about 9 ms over a 4K picture whatever the preset (RTX 4090), and reading
  a 4K screen takes 7, so waiting for each result just misses 60 a second. A stream that
  keeps falling behind (`LATE_ENOUGH`) therefore switches the encoder to
  `set_overlapped`: each call returns the picture before, so the encoding runs while the
  next screen is read, one frame later for the viewer.
- In software: OpenH264, constrained baseline, bit-rate mode with frame skipping. The
  crate only offers one slice a picture, which makes the encoder single-threaded, so
  `Software::slice` sets `SM_FIXEDSLCNUM_SLICE` through the raw API after the first
  (thrown away) frame; that halves the time a frame takes.
- Measured here (Ryzen 5700X3D, RTX 4090, 4K screen), frames a second and how much of one
  core the whole pipeline takes. On the card: 4K at 60 holds 60 for about 0.2 of a core
  (0.3 on a virtual display); 1080p at 60 in the app itself, 0.1. Scaling 4K to 1440p on
  the way costs 1.5 cores, to 1080p (a plain halving) 0.8: the screen's own size is the
  cheap one. In software: a 1080p screen in full motion at 60 costs a bit over half a
  core, and a 4K screen sent whole reaches 53 a second for 1.7 cores with little moving.
- `Settings.stream_height` (0 default, 720, 1080, 1440, 2160) caps the picture, never
  enlarges it; 0 is passed as `None` and the stream decides: 2160 where the card encodes,
  1440 in software, also after a fallback. `stream_fps` is 30 or 60. Read when a stream
  starts.
- Capture is a whole screen, never one window, opened by its id (`x11:<output name>`,
  `win:<device name>`) or not at all. X11: `XShmGetImage` on the root, with the pointer
  drawn on from XFixes (its image cached until XFixes says it changed); a RandR change
  forces a reopen. Windows: the `windows-capture` crate (Graphics Capture API); only the
  first picture is waited for, after that the newest is repeated. `supported()` is false
  on Wayland, in Steam's game mode, on macOS and on phones, and the interface then offers
  nothing.
- `Detector` (`detect/`, polled every 2 s by the shell while in a voice channel) reports the window in
  front if it is in full screen (`_NET_WM_STATE_FULLSCREEN`; on Windows, covering its
  monitor), is not ours and is not in `NOT_GAMES` (browsers, players, terminals). There is
  no list of games: it is a guess. It goes on reporting that window while it exists, since
  pressing the button means leaving the game. The stream is of the screen the game is on.
  A stream started from the game offer follows the game: when the game goes or moves to
  another screen it is announced again as plain "Screen"; a renamed window is announced
  again only while nobody watches, at most every 15 s. Announcing again is `stream_start`,
  which cuts viewers off once; a retitle command would avoid that.
- Watching: `watch.rs` hands the frames `Node::stream_watch` receives to the window over a
  Tauri `Channel` as raw bytes, and `stream/player.ts` decodes them with WebCodecs
  (`VideoDecoder`, codec string read from the SPS) onto the canvas in `Stage.tsx`. No
  `VideoDecoder`, no stream: the stage says so. If decoding falls behind or fails it starts
  watching again, which brings a fresh key frame, and gives up after four quick restarts.
  The window numbers each attempt (`watch`): `stream_unwatch` and `stream_ended` name it,
  so neither can end the attempt that replaced it. Measured on one machine: about three
  frames behind.

### UI contract

The UI calls `invoke(cmd, args)` and listens for events. In Tauri that is the `api` command and
the `tincan-event` event; in the dev server it is `POST /api/invoke/{cmd}` and `GET /api/events`
(SSE). Add a command by adding a variant to `Command` in `api.rs` and it is available in
both; its arguments are the variant's fields, checked by serde.

A command fails with `{ code, message }` (the dev server: any non-2xx with `{ error, code }`).
`message` is for the person; the interface decides by `code` only (`ApiError.code`), never
by the text: `locked`, `bad_password`, `not_here` (the room, member or picture is gone),
`in_use` (another copy has this data folder open), else `error`.

Commands: `get_state`, `set_name`, `create_room`, `join_room`, `leave_room`, `approve_join`,
`deny_join`, `remove_member`, `create_channel`, `send_message`, `get_messages`, `voice_join`,
`voice_leave`, `voice_set_muted`, `send_image` (base64 `data`, `width`, `height`, optional
`text`), `get_image` (returns `mime` and base64 `data`), `link_start` (returns `code` and
when it `expires`), `link_cancel` (`code`: only that offer), `link_join`, `fetch_image`,
`get_security`, `set_password` (`current`, `new`; null removes), `get_settings`,
`set_settings` (`settings`: an object with any of the fields), `set_volume` (`person`,
`volume`), `set_ignored` (`person`, `ignored`), `set_room_muted` (`room`, `muted`),
`set_focus` (`room` or null), `reset_invite`, `set_accepting`, `forget_declined`.
`remove_member` takes an optional `purge`, `send_image` an optional base64 `thumb`.

Settings that are lists or maps are changed one entry at a time (`set_volume`,
`set_ignored`, `set_room_muted`), never by sending the whole list back, so two changes at
once cannot undo each other. Every settings answer and event carries `rev`, which only goes
up; the interface keeps the highest it has seen.

`locked` and `unlock` (`password`) are answered by `Session` before there is a core, the
same in both shells.

Events (`UiEvent`, tagged by `type`): `profile`, `room` (a full `RoomView` snapshot, sent on any
non-message change), `room_removed`, `message`, `my_voice`, `image` (a missing image arrived),
`settings`, `link_done` (`code`: another device used the link code we were showing),
`resync` (messages were deleted, or this listener fell behind: fetch everything again;
`next_event` turns a lagging receiver into it), `closed` (the core has stopped).
A new field or event in `view.rs` needs `core.gen.ts` written again (the test says how).
The shells add `speaking` (also once, empty, when the core has stopped), `audio_error`, `update_ready`, and for streams `game` (what is
in full screen, or null), `stream_error` and `stream_ended` (`device`, `watch`).

Streams are Tauri-only commands like the updater's, not part of `api.rs`: `stream_info`
(whether this computer can show its screen, its screens, the game noticed, and `encoding`:
what is encoding our stream, which the interface shows under Live once someone watches), `stream_start`
(`source`, `title`, both optional), `stream_stop`, `stream_watch` (`room`, `device`, `watch`:
the window's number for this attempt, and a `Channel` for the frames) and `stream_unwatch`
(`watch`). One stream is watched at a time. A
`VoiceParticipant` has `stream` (a title) while its device is showing; `MyVoiceView` has
`stream` and `viewers` (people). The dev server shows who is live but cannot show or watch.

In views, member and message-author IDs are **person** IDs, and `me.id` is the person
(`me.device` is this device). Where a device matters it is separate: a join request's `id` is
the device to approve and `person` who it belongs to; a voice participant's `id` is the device
(which is what `speaking` reports) and `member` the person. `RoomView.is_owner` means the
room was made on this device; `mine` means the person owns it, perhaps from another device.
Approving, declining, removing and adding channels are offered on `mine`; the invite
controls and deleting on `is_owner`. `join_requests` and `invite` are the same on all the
owner's devices.

IDs are hex strings in JSON. Channel IDs are `u32` so they survive as JS numbers. Message IDs
are `author:seq`; messages are ordered by `(ts, id)`, with `ts` clamped to the time of receipt
so a wrong clock cannot push a message into the future.

Unread markers are UI-side: last-read timestamps per channel live in `localStorage`, and are
compared with `ChannelView.latest_ts` from the snapshot. A message counts as read only when
it is loaded, the window has focus and the list is at the bottom. Muted chatrooms
(`Settings.muted_rooms`) do not show as unread. `RoomView.status` is `joined`, `pending`,
`denied` or `removed`.

`RoomView.invite` is what to hand out, not `id`. An `ImageView` that is `held` is not coming
by itself. A picture that is here and could not be read shows *Try again*. Per-person voice volume travels as `VoicePacket.gain`, which the shell hands to
the mixer; the mixer plays the 8 most recent speakers at most.

## Conventions and gotchas

- **iroh is 1.6**, newer than most documentation and examples online. Read the source in
  `~/.cargo/registry/src/*/iroh-1.6.0` (its `examples/` especially) rather than relying on
  memory of older APIs. Names changed: `EndpointId`/`EndpointAddr`, `address_lookup`,
  `presets::N0`, `endpoint.online()`. cpal is 0.18 (stream config passed by value, typed
  `cpal::Error` with `kind()`).
- `NetMode::Default` uses n0's address lookup and relays. `NetMode::Local(MemoryLookup)` is for
  tests: relays off, endpoints registered on loopback in a shared table.
- Locks in `node/` are `std::sync::Mutex` and are never held across an `.await` (the two
  that serialise writers, `Room.append` and `Room.owner_lock`, are tokio mutexes and are).
  When two are needed together the order is room `state`, then `store`. `apply_batch` is
  synchronous on purpose.
- One data folder, one running copy: `Node::spawn` takes `tincan.lock` and fails with
  `in_use` if another process has it. Two copies on one database would hand out the same
  sequence numbers.
- Secrets (`SecretBytes`: device, profile and room keys, the vault key) are wiped when
  dropped and never printed. Link codes, invite tokens and passwords are plain bytes and
  strings, so what carries them does not print them either: `LinkMsg`, `ProfileState` and
  `JoinRequest` have a `Debug` written by hand, and `Command` has none. Keep it so when
  adding a field. With a password set a key found unsealed in the database is
  refused, not used. Deriving the key from the password runs off the async threads.
- Text from other people that ends up on screen loses what cannot be seen and what
  turns the text around it: `clean_name` for a name as typed (and a join request's),
  `shown_name` for one that arrives in an event (the event itself cannot be refused for
  its name, so the reducer cleans it, the same for everyone), `clean_label` for stream
  titles. Channel names are only checked as they always were (`check_name`).
- The window shows the app and nothing else: a plugin in `src-tauri/src/lib.rs` (`ours`)
  refuses any other address, since whatever is in the window can call every command.
- `reduce` is also used to rebuild state from disk at startup (room-key events first, then
  each member's), so it must not depend on arrival order: e.g. `Admit` only sets the display
  name for a member not seen before, so a later `Profile` wins either way.
- Size limits live in `event.rs` (`MAX_NAME_LEN`, `MAX_TEXT_LEN`, `MAX_MEMBERS`) and
  `wire/mod.rs` (`MAX_FRAME`). `src/limits.ts` mirrors them; fields are cut with `clip()`,
  by character, not with `maxLength`.
- The message list draws only the rows near the screen (`chat/MessageList.tsx`, arithmetic
  in `chat/window.ts`) and keeps the scroll position itself (`overflow-anchor: none`):
  find-in-page and selection reach only what is drawn.
- In the interface a command that can fail goes through `useAction`, so its dialog stays
  open with the reason and cannot be sent twice.
- The dev server is unauthenticated on localhost (it checks the Host header, and Origin
  where the browser sends one). It is a development tool, not a way to ship the app.
- Tauri debug builds load the UI from `http://localhost:1420`, so vite must be running
  (`npm run tauri dev` does this). The CSP in `tauri.conf.json` allows inline styles because
  React sets `style` attributes. The webview's own file drop is off (`dragDropEnabled:
  false`) so a dropped picture reaches the page once, and the opener may only open
  `http(s)` links.
- Closing the desktop window hides it (`src-tauri/src/tray.rs`); the app keeps running with
  a tray icon whose menu opens the window or quits. If no tray icon could be made, closing
  quits as before. `tauri-plugin-single-instance` makes a second launch show the running
  copy's window, which is also the way back on desktops that show no tray (stock GNOME); it
  is left out when `TINCAN_DATA_DIR` is set, so a second identity can still run alongside.
- `.github/workflows/check.yml` runs on every push and pull request, on Linux, Windows and
  macOS: `cargo test --locked` (which also fails if `src/api/core.gen.ts` is stale), `cargo clippy --locked --all-targets -- -D warnings`, the
  same lint for `tincan-audio` and `tincan-video` with `--features device`, the desktop app
  (`-p tincan`), and `npm run build`; on Linux also `cargo fmt --all -- --check`, `npm run lint` and `npm test`, and that
  `site/icon.svg` is still `src-tauri/app-icon.svg` (the website workflow checks that too);
  on Windows also the video crate with `--no-default-features --features device,card`. A
  separate job builds the Android debug APK and does not fail the run. The release workflow
  calls this workflow for the commit it publishes. The Windows and macOS test runs are new
  and have not run yet. The desktop crate cannot be compiled without the GTK packages, so
  on a machine without them this is where a change to `src-tauri` first gets checked.
- **Password** (optional, Settings › Security; `set_password`, `get_security`): the secret
  keys (device, profile, room keys and copies) are stored under a random vault key
  (XChaCha20-Poly1305), itself wrapped with Argon2id of the password (`kv` `vault`,
  `Store::seal`/`unseal`; a bare key is 32 bytes, a sealed one longer). The rest of the
  database and the images are not encrypted. With one set, `locked(data_dir)` is true and
  `Node::spawn` needs `Config.password`; `Session` then starts without a core and answers
  only `locked` and `unlock`, and the UI shows `Lock.tsx` and reloads once unlocked.
  Changing the password writes the newly wrapped keys beside the old and swaps them in one
  transaction, so a crash midway leaves one that works.
  It is asked for at start only: there is no locking again while running, no biometric
  unlock, and no recovery if it is forgotten.
- The Windows half of `crates/video` (`capture/windows.rs`, `detect/windows.rs`,
  `encode/amf/`, and `encode/nvenc/` and `encode/loader.rs` as built for Windows) was
  written on Linux and only type-checked (CI now does the same on a real Windows runner): `cargo clippy -p tincan-video
  --no-default-features --features device,card --target x86_64-pc-windows-msvc` (leaving
  OpenH264 out, which needs a C++ compiler for the target; `card`, the graphics cards'
  encoders, is a feature of its own for this). It has never run. Vendor libraries are
  loaded from System32 only (`loader::open`).
- Never drop a `Stream` while holding `Showing.live`: dropping joins the stream's thread,
  which may be waiting for that lock to say it failed.
- `crates/video/src/encode/nvenc/sys.rs` is made by `bindgen` (the `bindgen-cli` crate, with
  libclang) from `nvEncodeAPI.h` of NVIDIA's Video Codec SDK 12.0 (also in FFmpeg's
  `nv-codec-headers`), then given its heading by hand: `--allowlist-type` for
  `NV_ENCODE_API_FUNCTION_LIST`, `NVENCSTATUS`, `NV_ENC_PIC_FLAGS`, `NV_ENC_DEVICE_TYPE`
  and the parameter structures `encode/nvenc/mod.rs` fills in, `--allowlist-var 'NVENCAPI_.*'`,
  `--opaque-type` for the HEVC, AV1 and other structures it never touches,
  `--default-enum-style consts --no-prepend-enum-name --with-derive-default
  --no-derive-debug --no-layout-tests --no-doc-comments`. The header's GUIDs and
  structure versions are macros and static data bindgen leaves out: those used are
  written out in `nvenc/mod.rs`. A newer header raises the driver version needed.
- `encode/vaapi/sys.rs` and `encode/amf/sys.rs` are made the same way, types and numbers only. libva:
  from `va/va.h` and `va/va_enc_h264.h` of `libva-dev` 2.20, allowlisting the H.264
  encoding parameter structures, `VAImage`, `VACodedBufferSegment`, `VAConfigAttrib`,
  `VASurfaceAttrib`, the profile, entry point, buffer and attribute enumerations and the
  `VA_*` numbers `vaapi/mod.rs` uses. AMF: from `core/Factory.h`, `core/Buffer.h`,
  `core/Surface.h`, `components/Component.h` and `components/VideoEncoderVCE.h` of
  github.com/GPUOpen-LibrariesAndSDKs/AMF (1.5.3), **as C and for Windows**
  (`-- -x c --target=x86_64-pc-windows-msvc -ffreestanding`, with empty stand-ins for
  the system headers it includes and `wchar_t` defined as 16 bits): on Windows two
  functions in the component's table are the other way round than on Linux, so
  bindings made for Linux would call the wrong ones. The objects `amf/mod.rs` never
  looks inside were made opaque and are declared by hand at the top of the file.
- To run the desktop app without a second machine or windows popping up: two copies of
  `target/debug/tincan` on an `Xvfb` display with different `TINCAN_DATA_DIR`s, with
  `XDG_RUNTIME_DIR` pointed at an empty directory and `PULSE_SERVER=unix:/nonexistent` so
  they cannot open the real microphone and speakers and howl at each other, and
  `WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DISABLE_COMPOSITING_MODE=1
  LIBGL_ALWAYS_SOFTWARE=1` or the windows stay blank there. Build with `npm run build &&
  cargo build -p tincan --features tauri/custom-protocol`: the interface is then inside
  the binary and no vite is needed (a plain debug build loads `localhost:1420`, and a
  vite left running from before an `npm ci` answers 504 for every dependency, which
  shows as an empty window). Seed the two identities and their chatroom first with
  `tincan-dev` and `curl`, and stop it before starting the app on the same folder (one
  copy a folder). `xdotool` clicks and `ffmpeg -f x11grab` screenshots do the rest; a
  window marked `_NET_WM_STATE_FULLSCREEN` with `xprop` stands in for a game. Without a
  window manager the windows open on top of each other: `xdotool windowmove`. If `Xvfb`
  is not installed, `apt download xvfb` and `dpkg -x` give a binary that runs as it is.
- **No `title` attributes and no `<select>`.** WebKitGTK draws both as separate system
  windows, and Steam's game mode (gamescope) treats a new window as the app's window and
  rearranges the screen. Use `data-tip` (shown by `Tips` in `src/ui/`) and `Picker`. ESLint refuses both.
- In Steam's game mode (`tv.rs`, detected by `GAMESCOPE_WAYLAND_DISPLAY` or
  `XDG_CURRENT_DESKTOP=gamescope`) the window goes fullscreen, the webview is zoomed so the
  layout is always about 800 px tall whatever the screen's resolution, and there is no tray:
  closing quits. Written from friends' reports; never run on a Steam Machine by us.
- "Add a chatroom" asks create or join first and then shows one field. An invite code typed
  as the name of a new chatroom is joined instead (people did this).
- Don't use `pkill -f` with a pattern that also appears in the command line running it.
- The key picture (`src/ui/KeyArt.tsx`, pinned by a test) is drawn from the person's ID alone: 64 bits pick
  the mirrored 8×8 pattern, four more bytes the colours. Changing how it is drawn changes
  everyone's picture, which defeats its purpose; treat it as frozen.
- Narrow layout: at 860 px the member list, and at 700 px the rail and sidebar, become panels
  that slide over the conversation (`pane` in the store). The desktop window cannot get that
  narrow; this is for phones and the browser.
- UI look: own palette (warm amber accent on dark ink). Dark is the default regardless of the
  system setting; Settings can switch to light (`data-theme` on `<html>`, stored in `localStorage`),
  all colours through CSS variables in `styles/tokens.css`. Keep it distinct rather than copying
  Discord's visuals.

## Packaging and releases

- **The version lives only in `package.json`**; `tauri.conf.json` points at it
  (`"version": "../package.json"`). The Cargo crate versions are not used for releases.
- `.github/workflows/release.yml` runs on pushes to `main` that touch `package.json` (or by
  hand). Jobs, in order: `version` stops if `vX.Y.Z` is already published (a failed lookup
  fails the run rather than counting as "not released") and otherwise insists the tag exists,
  is exactly the commit being built, and is on main; `check` runs the whole Check workflow for
  that commit; `prepare` deletes any draft left by an earlier run and makes one empty draft;
  `build` (one job per system, `tauri-apps/tauri-action`) uploads into that draft by ID,
  and `android` adds the phone app;
  `publish` then looks at the draft itself and only makes it public if every installer is
  there once, nothing is from another version, the APK is signed with the Android key,
  every update signature verifies (minisign)
  against the public key in `tauri.conf.json`, and `latest.json` names windows-x86_64,
  darwin-x86_64, darwin-aarch64 and linux-x86_64 and points only at files of this release.
  Release with `npm version patch && git push --follow-tags`. The tag has to be pushed with
  the commit: without it `version` fails at once and says so.
- The build jobs each add their part to `latest.json` (read, change, upload), so one can
  overwrite another's. `publish` catches that and says which system's build job to run again
  ("Re-run failed jobs" keeps the draft; a full re-run starts a clean one).
- Every action in the workflows is pinned to a full commit hash, with the version in a
  comment, because they run beside the update signing key. To move one:
  `git ls-remote https://github.com/<owner>/<repo> 'refs/tags/<tag>^{}'` (without `^{}` for a
  tag that is not annotated), and read what changed. The Rust toolchain comes from the
  runner's own rustup, not an action. Workflows have read-only permissions except the jobs
  that upload (`prepare`, `build`, `publish`, the Pages deploy).
- The rewritten release workflow has not run yet: the first release with it is the test,
  the `minisign` step in particular (it assumes Tauri's `.sig` files are base64 of a minisign
  signature, as the public key is, and that `.deb`/`.rpm` signatures are optional).
- Node 24 everywhere: `.nvmrc`, `node-version` in the workflows, and action versions that
  themselves run on Node 24.
- Targets: Windows NSIS installer (per-user, no admin), macOS universal `.dmg`, Linux
  AppImage + `.deb` + `.rpm` built on Ubuntu 22.04 for older-glibc compatibility, and an
  Android `.apk` (see *Android*). The AppImage
  is the Steam Machine / Steam Deck download.
- macOS: `src-tauri/Info.plist` carries the microphone usage string (without it the app is
  killed on first mic access) and `Entitlements.plist` the audio-input entitlement. Builds are
  ad-hoc signed (`signingIdentity: "-"`) unless the `APPLE_*` secrets are set, in which case the
  workflow signs with a Developer ID and notarizes.
- Windows builds are not code signed (SmartScreen warning).
- **Auto-update** (`src-tauri/src/update.rs`, `tauri-plugin-updater`): release builds get the
  feed URL at compile time from `TINCAN_UPDATE_URL` (the workflow sets it to the repo's
  `releases/latest/download/latest.json`); builds without it never check. The app checks 15 s
  after start and every 6 hours, downloads and verifies in the background, emits
  `update_ready`, and installs only when the user clicks *Restart to update* (on Windows
  installing ends the app, so it must not happen unprompted). The core is stopped only
  once the install has worked, except on Windows where it has to be first: there a failed
  install restarts the app rather than leave it without a core. Commands: `app_info`,
  `check_update`, `install_update`. These are Tauri-only, not part of `api.rs`. So is
  `audio_devices` (in `voice.rs`), which lists inputs and outputs for Settings.
- Updates are signed with a minisign key. The public key is in `tauri.conf.json`
  (`plugins.updater.pubkey`); the private key is kept outside the repository and must be the
  `TAURI_SIGNING_PRIVATE_KEY` repository secret. Never commit it, and never regenerate it:
  installed copies would reject every later update.
- Updater artifacts and signatures are only produced with
  `--config src-tauri/tauri.release.conf.json` (the workflow passes it), so plain local
  `tauri build` works without the key.
- To test updating locally: build two versions with `--config` overrides for `version` and
  `plugins.updater.dangerousInsecureTransportProtocol`, set `TINCAN_UPDATE_URL` to a local
  `http.server` serving a hand-written `latest.json`, and run the older AppImage. This was done
  once on Linux and the AppImage replaced itself and restarted correctly. Windows and macOS
  updating are untested.
- When running as an AppImage the app sets `WEBKIT_DISABLE_DMABUF_RENDERER=1`, the usual fix
  for a blank WebKitGTK window on Arch-based systems such as SteamOS.
- The workflow sets `CMAKE_POLICY_VERSION_MINIMUM=3.5` because the Opus sources bundled by
  `audiopus_sys` declare a CMake minimum that CMake 4 rejects.
- Only the Linux bundles have been built and run locally. The Windows and macOS jobs, and the
  macOS universal cross-build of Opus in particular, are unproven until the workflow first runs.

### Android

- The Android project is checked in at `src-tauri/gen/android` (the rest of `src-tauri/gen`
  is ignored). It was generated by `tauri android init` and then edited by hand: the manifest
  asks for `RECORD_AUDIO`, and `MainActivity.kt` requests it at first launch because the
  native audio code cannot. `src-tauri/tauri.android.conf.json` gives it its own identifier
  (`chat.tincan.app`) and a minimum of Android 8 (API 26), which cpal's AAudio backend needs
  to link.
- Nothing is backed up or copied to a new phone: `allowBackup="false"`, and both rule files
  (`res/xml/data_extraction_rules.xml` for Android 12 and later, `backup_rules.xml` before)
  exclude every domain, because from Android 12 a phone-to-phone transfer can go ahead
  whatever `allowBackup` says. The database holds the device's signing keys and its numbered
  log: a restored copy beside a phone still in use is two devices with one key, and one older
  than what peers hold signs under numbers already used. Until restoring is designed (a
  recovered phone should come back as a new device), linking a second device is the way to
  keep a profile. For when it is: Tauri's `app_data_dir` on Android is the app's data
  directory, which the backup rules call the `root` domain, not `file`.
- `MainActivity.kt` still asks for the microphone at launch. Asking at the first voice join
  needs a Tauri mobile plugin command (Kotlin `requestPermissions`, Rust glue) that the
  interface awaits before `voice_join`, with a denied state.
- `tauri-plugin-updater` is a desktop-only dependency. On mobile `update_mobile.rs` stands in
  for `update.rs` with the same three commands, so the window's code does not differ.
- Build with the Android SDK, an NDK and a JDK installed, and the Rust Android targets added:

  ```
  export ANDROID_HOME=... NDK_HOME=$ANDROID_HOME/ndk/<version> JAVA_HOME=...
  export ANDROID_NDK_ROOT=$NDK_HOME          # CMake needs this to cross-compile Opus
  export CMAKE_POLICY_VERSION_MINIMUM=3.5
  npx tauri android build --debug --apk --target aarch64
  ```

  This has produced a debug APK on Linux (NDK 27), and without `--debug` a release one. It
  has never been installed or run, so whether audio, the file picker and the layout behave
  on a real phone is unknown. The Check workflow builds the debug APK on every push in a
  job that reports failure without failing the run. Gradle needs a full JDK (`JAVA_HOME`),
  not just a Java runtime.
- **It is released all the same**, since 0.4.0, as `Tincan_x.y.z_android_arm64.apk` (64-bit
  ARM only) on the release and the website, labelled as little tried. The release
  workflow's `android` job builds it and signs it with a key of its own: a keystore kept
  outside the repository, in the `ANDROID_KEYSTORE` (base64) and
  `ANDROID_KEYSTORE_PASSWORD` repository secrets, alias `tincan`. `app/build.gradle.kts`
  signs a release build when `TINCAN_ANDROID_KEYSTORE` (a path) and
  `TINCAN_ANDROID_KEYSTORE_PASSWORD` are set and leaves it unsigned otherwise. `publish`
  checks the APK's certificate against the fingerprint written in the workflow
  (`ANDROID_CERT`). Like the update key, never commit it and never regenerate it: Android
  refuses an update signed with another key, and uninstalling deletes the person's keys.
  The phone app does not update itself (`update_mobile.rs`): people install the next APK
  over it. The version code comes from `package.json` (0.4.0 is 4000).

## Testing

- `crates/core/tests/` is the main safety net, one file a subject. `chat.rs`: join approval
  and denial, sync both ways, member-to-member sync with the owner offline, catch-up after
  restart, renames, voice frames reaching only the same channel, mute, remove and re-admit.
  `images.rs`: images arriving, including from a member with the owner gone; held images
  and previews. `devices.rs`: linking devices in both directions, automatic admission,
  rename and room list sync between devices, removing a person with two devices; a room
  made on a linked device; owner
  actions from a linked device, with the device the room was made on both running and
  gone, the linked device taking join requests meanwhile and handing them back; a room log
  split between two owner devices and repaired. `limits.rs`: the posting limit, ignoring
  and un-ignoring, remove-and-delete, declined and paused requests, a replaced invite code;
  seven data-saver devices as a partial mesh, with voice presence and audio across it.
  `password.rs`. `screen.rs` (`showing_a_screen`): who may watch, key frames first, a
  viewer who falls behind, stopping. Add to them when changing the protocol or the reducer.
- `wire::pinned` holds the bytes of one of each event and wire message that names
  somebody, for fixed keys, taken from the code before the IDs became types: its expected
  values must never change.
- Core unit tests sit beside what they test: the reducer, also that it comes to the same
  state whatever order events arrive in; a write the database refuses, of our own events
  and of a peer's; decoders of old wire forms,
  random bytes into every decoder and the picture-header reader, settings, the vault,
  error codes, and a write the database refuses leaving nothing behind.
- `crates/audio` unit tests cover: the codec round trip with a lost packet, recovery of a
  lost frame from the next packet, DTX; the mixer (restart after rejoin, late and repeated
  packets, silence not filled in, trimming, per-speaker gain, the eight-speaker cut-off,
  mixing range); the resampler (duration, chunking, aliasing, zero rate); the sample queue
  across two threads; the downmix; device supervision (loss, retry, stop); and the session
  with fake devices (start/stop, packets outside a call, channel switch, mute, device
  change, speaking, the thread).
- `crates/video` unit tests cover: pictures and bounded copies (`picture.rs`); colours,
  scaling, padded rows and too-small sizes (`convert.rs`); the worker pool; the generic
  encoder with a stand-in backend (sizes, overlap, stopping after an error); pacing and key
  frames; the stream loop with stand-ins for screen and encoder (idle, card failing
  mid-stream, software failing too, screen gone, panic, overlap, stopping promptly);
  choosing a screen by id; the game detector; the check an untried encoder must pass and
  its note on disk; the VA-API headers, including the slice header parsed back. On a
  machine whose card has an encoder (they pass saying so otherwise, also when the card is
  there but busy or out of memory): round trip, the card's
  colour conversion with a gradient in padded rows, and overlap on the card.
- `npm test` drives the state layer (`createApp` with a hand-answered core,
  `state/testing.ts`) through loading, paging, resync, removal, unread and settings
  orderings; the stream player; linkify; the image cache; focus in dialogs (jsdom); and
  pins the key picture for four IDs; the composer (sending, the clip, a dropped picture, a
  failed send), the lightbox, and Boot/Lock (password, wrong password, a failed start) in
  jsdom; picture metadata stripping from hand-made files; the message list's windowing.
  Not covered: anything Tauri-only, and the message list in WebKit (it was run in Chromium
  and Firefox only, never in the desktop app with a long history).
- `crates/devserver` has one test: which Host and Origin headers are answered. `src-tauri`
  has two: stream watches arriving out of order, and which addresses the window may load.
- Wanted and not written: a room with tens of thousands of events joined by a new device;
  the per-device budgets and a member's false claims about our log at the level of whole
  clients; `Session`; a removal while images are being fetched.
- The desktop app as it is now was run on Linux/X11, two copies on a virtual display (see
  the gotcha above for how): approving a join, messages, both in a voice channel (with no
  sound devices), showing the screen on the graphics card, watching, stopping, and
  leaving voice while being watched. Not run since the restructuring: sound through real
  devices in the app (`mic-check` did open them), a detected full-screen window, the
  updater, the tray. What follows was true of the code before.
- Streaming was run end to end on Linux/X11 (two copies of the app on a virtual display).
  In software: start from the button and from a detected full-screen window, watch, full
  window, stop, leave voice. On the graphics card: start from the button and watch, also
  as the first thing after launch.
- UI changes can be checked in a browser against two `tincan-dev` instances on different ports
  and data dirs (they talk over the real iroh network).
- Not covered by anything automated: actual audio between two machines, and anything of
  streaming between two machines or on Windows.
- Never run at all: encoding on an AMD card, on either system (see *Showing a screen*).
  The first person to stream from one is the test; `screen-check` on their computer
  says which encoder it got and, if software, why.

## Known gaps

Found by reading the code against three reviews and left as they are, because each needs
a decision about the protocol or cannot be tried here. Narrow, but real.

- **Two owner devices that both acted while out of touch.** The repair says both events
  again, so a `Remove` said again after the person was let back in removes them again;
  the event that lost stays in a member's `messages` as a notice; automatic admission of
  a person's further device is signed where the request arrives, not through
  `owner_route`.
- **A member's own log is never checked for two events under one number.** A device is
  kept from causing it (`fresh`, `own_claim`), but: a peer that holds none of our log
  clears `fresh` like any other; a claim lapses after 30 s while `Have`s go once a minute;
  a database put back from a copy is not `fresh` at all.
- **The invite token and "not taking requests" are only told by the device the room was
  made on.** A device linked later, given the key by another device while that one is
  off, stands in taking requests on the bare room ID. The owner still has to approve.
- **A person's first device hearing of a room from a linked one** asks without a
  certificate (it has none) and, if the room has an invite token, without that: it is
  denied, which is final for it, and dismissing that entry tells the linked device to
  leave too. Rooms made on a linked device by 0.4 keep the device as their member.
- **Leaving a room and making one are each two writes.** A crash between them leaves a
  room the other devices were told we left, or a room with no events.
- **A removed device that comes back after more than 512 room events** is not told it was
  removed. **A re-admission that arrives more than half a second after the removal** is
  not seen: the room is off the network by then, and they join again by code.
- **Pictures.** A file that is damaged rather than missing is shown as broken and served.
  After losing the image folder everything is fetched again whatever the data-saver
  settings say. The cache limit will delete the only copy of a picture we posted once
  nothing else is left to delete.
- **A message can be dated as far back as its author likes** (only the future is
  clamped), so a modified client can put messages above everyone's history.
- **A watcher's window that stops reading** lets frames pile up in memory in the shell:
  the Tauri channel does not push back.
- **Starting replays every event of every room**, under the store's lock.
- **The dev server** answers any local program that sends no `Origin`.
- **Video.** Rearranging monitors mid-stream can end the stream (each RandR event counts
  as a failed read). A card that hangs, rather than fails, holds the stream's thread, and
  stopping waits for it. On Windows stopping can take two or three seconds; VA-API's
  per-segment status is not read. None of the Windows and AMD paths has run.
- **Audio.** Up to 200 ms of microphone recorded in one channel can be sent to the next
  on switching. Three packets arriving in reverse order are taken for a restart.
- **Releases.** The three build jobs each hold the signing key and write access; `publish`
  detects a damaged draft, it does not prevent one. On Windows an update that fails to
  install restarts the app without saying why.
- **`Inner` and `Room` are long lists of separately locked fields.** The lock order is
  in prose only.

## Not built yet

- A finished phone app. See *Android* under Packaging: an APK is released, but has never
  been run on a device by us. Still missing: an in-app scanner for the link QR code (the
  phone's own camera app can read it, then paste), updating from inside the app, a build
  for 32-bit ARM, a store listing, anything for iOS.
  A phone app cannot stay connected in the background, and with no server there is nothing
  to send it a push notification.
- Unlinking a device. A lost phone keeps the profile key; the only remedy today is for room
  owners to remove the person and for them to start a new profile.
- Files other than images. Images are sent whole, 8 MB at most (the UI scales down anything
  over 16 megapixels first). JPEGs are redrawn; PNG, WebP and GIF have their metadata cut
  out without touching the picture (`chat/strip.ts`); a GIF that cannot be followed is
  sent as it is.
- Telling members the current invite code after the owner replaces it.
- Detecting a metered connection: data saver is a switch, on by default on phones.
- Notifications, message editing and deletion, typing indicators.
- Push to talk, echo cancellation, deafen.
- For streams: the game's sound (viewers hear only the voice channel); Intel's
  encoder on Windows (Quick Sync), without which those computers encode in software;
  for AMD cards, converting the colours on the card as NVIDIA's does; scaling on the card, and
  reading the screen straight into it instead of through memory; showing the screen on
  Wayland (needs the
  ScreenCast portal and PipeWire), in Steam's game mode and on macOS; one window rather
  than a whole screen; lowering the bit rate for a viewer with a slow connection (they
  skip to key frames instead); watching more than one stream at once, or in the browser
  dev client. A room's member with an old version shows as in voice but never as live.
- Controller support. In Steam's game mode a friend's Steam Controller moved the pointer but
  its clicks did nothing; cause unknown (the tooltip windows may have been taking focus).
- Replacing the invite code, pausing requests, letting declined people ask again and
  deleting the room from another device than the one the room was made on.
- Fingerprint or face unlock, locking again after a while, and encrypting the message
  history and images at rest (the password covers the keys only).
- Removal is not retroactive for the person removed: they keep what they already received,
  and there is no key rotation.
