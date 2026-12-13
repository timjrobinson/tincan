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
npm run build                   # type-check (tsc) and bundle the UI into dist/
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

# Debug logs from the end-to-end test
TINCAN_TEST_LOG=1 cargo test -p tincan-core chat_between -- --nocapture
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
| `crates/core` | `tincan-core` | Identity, rooms, signed event log, sync, join approval, voice transport, storage. No UI, no audio devices. |
| `crates/audio` | `tincan-audio` | Opus encode/decode, jitter buffer, mixer, resampler. Microphone and speakers (cpal) behind the `device` feature. |
| `crates/video` | `tincan-video` | Showing a screen: BGRA to YUV with scaling, H.264 encoding (the graphics card's encoder where it is NVIDIA's or AMD's, else OpenH264). Screen capture and full-screen game detection behind the `device` feature (X11, Windows). |
| `src-tauri` | `tincan` | Desktop shell (Tauri 2). One command, one event, plus the glue between core voice and audio devices, and between screen capture and the core. |
| `crates/devserver` | `tincan-dev` | Development shell: serves `dist/` and the same API over HTTP + server-sent events on localhost. No audio. |
| `src` | | The interface: React 19 + TypeScript + Vite. Hand-written CSS, no component library. |
| `site` | | The website: one static page, published to GitHub Pages by `.github/workflows/pages.yml`. |

Core files:

- `types.rs`: events, wire messages, limits, and the JSON view structs handed to the UI.
- `state.rs`: `RoomState` and its reducer (`check` decides if an event is acceptable, `reduce`
  folds it in and returns effects).
- `store.rs`: SQLite (`tincan.db` in the data dir).
- `node.rs`: `Node`, the running client. Endpoints, connections, sync, joining, voice.
- `api.rs`: `dispatch(node, cmd, json_args)`, the single command surface every shell exposes.
- `tests/e2e.rs`: several clients in one process over loopback.

UI files: `api.ts` (transport + types), `store.ts` (state, event handling, unread tracking),
`App.tsx` (shell, rail, welcome/empty/pending screens), `Sidebar.tsx`, `Chat.tsx`,
`Members.tsx`, `dialogs.tsx`, `ui.tsx` (icons, avatar, key picture and its hover card, modal),
`images.ts` (preparing a picture to send, loading received ones), `styles.css`.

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

Everything durable in a room is a `SignedEvent { author, seq, payload, sig }`. The signature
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
re-admission case in `tests/e2e.rs` passing.

Normally `upto` is the owner's head for that member. "Remove and delete" (`remove_member` with
`purge`) sets it to 0 instead, which deletes everything they wrote for everyone, their pictures
included (`sweep_blobs`); the core then emits `resync` so the UI reloads.

Events that are validly signed and authorised are always stored, even if they make no sense
(e.g. a message to an unknown channel), because rejecting one would block that author's log.

### Protocols

Two ALPNs, both length-prefixed postcard frames on one bidirectional stream.

`tincan/join/1`, joiner to the room's endpoint:
1. Joiner sends `JoinRequest { name }`.
2. Owner replies `Info { room_name }` and records the request (persisted, shown in the UI).
3. On approval the owner appends an `Admit` event and replies `Approved { admit, owner,
   room_name }`; on refusal `Denied`. If the joiner has disconnected they get the answer on
   their next retry (they retry every few seconds while pending).

   A request is turned away with `Denied`, without the owner seeing it, if the requester or
   person was declined before (table `join_declined`, cleared by `forget_declined`), if the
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
   a lost frame would spoil every one after it anyway. Each viewer has a queue of
   `VIEWER_QUEUE` frames (`ViewerQueue`); one who falls behind has it emptied and is sent
   nothing until the next key frame, which `StreamDemand.key` going up asks the shell for.
   `StreamDemand.viewers` tells the shell whether to capture at all. Up to `MAX_VIEWERS`,
   each sent its own copy. Leaving or changing the voice channel ends the stream.

8. Images: the log holds only `Image { hash, size, .. }` (BLAKE3). To get the bytes a peer
   opens another bidirectional stream on the same connection, sends `BlobRequest`, and reads
   a `BlobReply` frame followed by the raw bytes to the end of the stream. `blob_loop` (one
   task per joined room) fetches whatever `room_blobs` lists as missing, from any connected
   peer, when an image event or a new connection wakes it. Bytes are checked against the hash
   and size, sniffed for type (`image_mime`: PNG, JPEG, GIF, WebP only) and stored as files in
   `images/` in the data dir. A peer only serves images the room's log refers to.

`tincan/link/1`, between devices of one person, on the device's main endpoint:
- Linking: an existing device makes a one-time code (`link_start`: its endpoint ID plus a
  16-byte token, 96 hex characters, ten minutes, shown as text and QR). The new device sends
  `Claim { token }` and gets `Grant { profile }`, the profile secret. It may have no rooms.
  Either device can be the first: phone then PC works the same as PC then phone.
- Staying in step: devices keep a connection to each other (`profile_loop`), open with
  `Hello { cert }`, and exchange `State`: the name with its timestamp, the set of devices, and
  a last-writer-wins list of `(room, joined, ts)` (table `profile_rooms`). A room new to a
  device is joined (with its certificate); a tombstone makes it leave. A device that holds a
  room's key ignores tombstones for it and re-asserts the room, so leaving on a phone cannot
  delete a chatroom its PC owns. Devices also learn of each other from room state.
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

- Each member connection has token buckets (`Bucket`) for events and bytes received, sync
  requests, voice-state changes and voice frames. Over budget the reader sleeps, so the
  excess waits in the sender's QUIC buffers. Bursts are large enough for real catching up.
- Catching a peer up is one task per connection (`send_missing`), feeding a 2-slot queue;
  new events go through a bounded queue of their own and a peer that overflows it is
  disconnected. Frames are cut by bytes (`BATCH_BYTES`), not only by count.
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
  (`Settings::policy`) are in `types.rs`. Data saver is on by default where
  `Config.data_saver` is set (phones). With it on, a room is only connected while it has
  the UI's focus (`set_focus`) or we are in voice there, plus five minutes after, plus 45
  seconds every quarter of an hour (`awake`, top of `dial_loop`).

### Voice

Mono, 48 kHz, 20 ms Opus frames at 32 kbit/s with FEC and DTX (silence is not sent). The mesh
is full: each speaker sends to every listener, each listener decodes per peer through a small
jitter buffer (60 ms cushion, 240 ms cap) and mixes with a soft limiter. `src-tauri/src/voice.rs`
starts the audio `Engine` when the core reports we are in a voice channel and stops it when we
leave, and emits who is speaking every 100 ms on change. There is no echo cancellation.

The output and microphone can be chosen in Settings (`Settings.audio_out`, `audio_in`: device
IDs as `tincan_audio::devices()` lists them, empty for the system default; the core only
stores them). Changing one mid-call restarts the engine; a chosen device that is gone falls
back to the default. On Linux cpal is built with its `pulseaudio` feature (pure Rust, no
system package) and prefers that host whenever a PipeWire or PulseAudio socket exists,
because ALSA alone shows a sound server as a single "default" device. Through that host
`low_latency` asks for a 10 ms buffer: the server's own default is a second or two. Speakers
are opened before the microphone, which can take two seconds to wake.

### Showing a screen

`Node::stream_start(title)` only announces; the shell (`src-tauri/src/stream.rs`) runs a
`tincan_video::Stream`, a thread that reads the screen (`Capturer`), converts and scales
(`Converter`: BT.709 limited range; halving, then bilinear), encodes (`codec::Encoder`) and
hands each frame to `Node::stream_send`. It holds the screen, and an encoder, only while
`StreamDemand.viewers` is above zero, and makes a key frame when `key` changes, at most one
every `KEY_GAP`.

- `codec::Encoder` is H.264 either way, with no periodic key frames, at `bitrate_for`:
  about 6 Mbit/s for 1080p at 60, 9 for 1440p, 17 for 4K. It is the graphics card's encoder
  if `codec::hardware()` (an encoder is started once to find out), else software; the
  card refusing a particular stream (too large a picture, no session free) also falls
  back to software. `TINCAN_SOFTWARE_ENCODER` set to anything forces software.
- On an NVIDIA card: NVENC (`nvenc/`), on Linux and Windows. Nothing is linked: the
  driver's `libnvidia-encode` and `libcuda` (`nvEncodeAPI64.dll`, `nvcuda.dll`) are
  opened when first wanted, and the card is reached through a CUDA context, the one way
  that is the same on both systems. Interface version 12.0, so drivers from late 2022.
  High profile, constant bit rate, the card's low-latency tuning. `nvenc/sys.rs` is
  generated (below). A screen sent at its own size goes to the card as BGRA and the card
  converts it (`encode_bgra`; a test holds its colours to `Converter`'s); only a scaled
  one is converted here first, and that scaling then costs more than everything else.
- On an AMD card (`codec::Card::Amd`, module `amd`): VA-API on Linux (`vaapi/`, Mesa's
  `radeonsi`; `libva` and `libva-drm` opened when first wanted, the card found by
  trying `/dev/dri/renderD*`), AMD's AMF on Windows (`amf/`, `amfrt64.dll` from the
  driver, a Direct3D 11 context). Tried only when there is no NVIDIA encoder. Both take
  the picture as `Planes` (copied in as NV12), never as BGRA (`Encoder::takes_bgra`), so
  the conversion stays on the processor. **Neither has ever run: there was no AMD card
  to run them on.** That is what `check.rs` is for: the first time a card of this kind
  is asked about (`amd::problem`), it encodes fourteen small moving pictures on a
  thread of its own (a hang or a panic counts as failing), with a
  key frame asked for midway and the second half overlapped, and our own decoder has to
  give back the same pictures at the right size; anything else and the computer encodes
  in software, and `codec::describe` (printed by `screen-check`) says what went wrong.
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
  enlarges it; 0 means 2160 where the card encodes and 1440 otherwise (decided in the
  shell's `stream_start`). `stream_fps` is 30 or 60. Read when a stream starts.
- Capture is a whole screen, never one window. X11: `XShmGetImage` on the root, with the
  pointer drawn on from XFixes. Windows: the `windows-capture` crate (Graphics Capture API).
  `supported()` is false on Wayland, in Steam's game mode, on macOS and on phones, and the
  interface then offers nothing.
- `Detector` (polled every 2 s by the shell while in a voice channel) reports the window in
  front if it is in full screen (`_NET_WM_STATE_FULLSCREEN`; on Windows, covering its
  monitor), is not ours and is not in `NOT_GAMES` (browsers, players, terminals). There is
  no list of games: it is a guess. It goes on reporting that window while it exists, since
  pressing the button means leaving the game. The stream is of the screen the game is on.
- Watching: `watch.rs` hands the frames `Node::stream_watch` receives to the window over a
  Tauri `Channel` as raw bytes, and `Stream.tsx` decodes them with WebCodecs
  (`VideoDecoder`, codec string read from the SPS) onto a canvas. No `VideoDecoder`, no
  stream: the stage says so. If decoding falls behind or fails it starts watching again,
  which brings a fresh key frame. Measured on one machine: about three frames behind.

### UI contract

The UI calls `invoke(cmd, args)` and listens for events. In Tauri that is the `api` command and
the `tincan-event` event; in the dev server it is `POST /api/invoke/{cmd}` and `GET /api/events`
(SSE). Add a command by adding it to `api.rs` and it is available in both.

Commands: `get_state`, `set_name`, `create_room`, `join_room`, `leave_room`, `approve_join`,
`deny_join`, `remove_member`, `create_channel`, `send_message`, `get_messages`, `voice_join`,
`voice_leave`, `voice_set_muted`, `send_image` (base64 `data`, `width`, `height`, optional
`text`), `get_image` (returns `mime` and base64 `data`), `link_start`, `link_cancel`,
`link_join`, `fetch_image`, `get_security`, `set_password` (`current`, `new`; null removes),
`get_settings`, `set_settings` (`settings`: an object with any of
the fields), `set_focus` (`room` or null), `reset_invite`, `set_accepting`, `forget_declined`.
`remove_member` takes an optional `purge`, `send_image` an optional base64 `thumb`.

Events (`UiEvent`, tagged by `type`): `profile`, `room` (a full `RoomView` snapshot, sent on any
non-message change), `room_removed`, `message`, `my_voice`, `image` (a missing image arrived), `settings`, `resync`
(sent by the core when messages were deleted).
The shells add `speaking`,
`audio_error`, `update_ready` and `resync` (events were dropped: refetch everything), and for
streams `game` (what is in full screen, or null), `stream_error` and `stream_ended`.

Streams are Tauri-only commands like the updater's, not part of `api.rs`: `stream_info`
(whether this computer can show its screen, its screens, the game noticed), `stream_start`
(`source`, `title`, both optional), `stream_stop`, `stream_watch` (`room`, `device`, a
`Channel` for the frames) and `stream_unwatch`. One stream is watched at a time. A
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

Unread markers are UI-side: last-read timestamps per channel live in `localStorage`. Muted
chatrooms (`Settings.muted_rooms`) do not show as unread.

`RoomView.invite` is what to hand out, not `id`. An `ImageView` that is `held` is not coming
by itself. Per-person voice volume travels as `VoicePacket.gain`, which the shell hands to
the mixer; the mixer plays the 8 most recent speakers at most.

## Conventions and gotchas

- **iroh is 1.6**, newer than most documentation and examples online. Read the source in
  `~/.cargo/registry/src/*/iroh-1.6.0` (its `examples/` especially) rather than relying on
  memory of older APIs. Names changed: `EndpointId`/`EndpointAddr`, `address_lookup`,
  `presets::N0`, `endpoint.online()`. cpal is 0.18 (stream config passed by value, typed
  `cpal::Error` with `kind()`).
- `NetMode::Default` uses n0's address lookup and relays. `NetMode::Local(MemoryLookup)` is for
  tests: relays off, endpoints registered on loopback in a shared table.
- Locks in `node.rs` are `std::sync::Mutex` and are never held across an `.await`. When two
  are needed together the order is room `state`, then `store`. `apply` is synchronous on
  purpose; `room.append` serialises local writes so two cannot take the same sequence number.
- `reduce` is also used to rebuild state from disk at startup (room-key events first, then
  each member's), so it must not depend on arrival order: e.g. `Admit` only sets the display
  name for a member not seen before, so a later `Profile` wins either way.
- Size limits live in `types.rs` (`MAX_NAME_LEN`, `MAX_TEXT_LEN`, `MAX_MEMBERS`, `MAX_FRAME`).
  The composer's `maxLength` mirrors `MAX_TEXT_LEN`.
- The dev server is unauthenticated on localhost (it only checks the Host header). It is a
  development tool, not a way to ship the app.
- Tauri debug builds load the UI from `http://localhost:1420`, so vite must be running
  (`npm run tauri dev` does this). The CSP in `tauri.conf.json` allows inline styles because
  React sets `style` attributes.
- Closing the desktop window hides it (`src-tauri/src/tray.rs`); the app keeps running with
  a tray icon whose menu opens the window or quits. If no tray icon could be made, closing
  quits as before. `tauri-plugin-single-instance` makes a second launch show the running
  copy's window, which is also the way back on desktops that show no tray (stock GNOME); it
  is left out when `TINCAN_DATA_DIR` is set, so a second identity can still run alongside.
- `.github/workflows/check.yml` tests the core and compiles the desktop app on Linux, Windows
  and macOS on every push. The desktop crate cannot be compiled without the GTK packages, so
  on a machine without them this is where a change to `src-tauri` first gets checked.
- **Password** (optional, Settings › Security; `set_password`, `get_security`): the secret
  keys (device, profile, room keys and copies) are stored under a random vault key
  (XChaCha20-Poly1305), itself wrapped with Argon2id of the password (`kv` `vault`,
  `Store::seal`/`unseal`; a bare key is 32 bytes, a sealed one longer). The rest of the
  database and the images are not encrypted. With one set, `locked(data_dir)` is true and
  `Node::spawn` needs `Config.password`; the shells then start without a core, answer only
  `locked` and `unlock` themselves, and the UI shows `Lock.tsx` and reloads once unlocked.
  It is asked for at start only: there is no locking again while running, no biometric
  unlock, and no recovery if it is forgotten.
- The Windows half of `crates/video` (`screen/windows.rs`, `amf/`, and `nvenc/` as built
  for Windows) was written on Linux and only type-checked: `cargo clippy -p tincan-video
  --no-default-features --features device,card --target x86_64-pc-windows-msvc` (leaving
  OpenH264 out, which needs a C++ compiler for the target; `card`, the graphics cards'
  encoders, is a feature of its own for this). It has never run.
- `crates/video/src/nvenc/sys.rs` is made by `bindgen` (the `bindgen-cli` crate, with
  libclang) from `nvEncodeAPI.h` of NVIDIA's Video Codec SDK 12.0 (also in FFmpeg's
  `nv-codec-headers`), then given its heading by hand: `--allowlist-type` for
  `NV_ENCODE_API_FUNCTION_LIST`, `NVENCSTATUS`, `NV_ENC_PIC_FLAGS`, `NV_ENC_DEVICE_TYPE`
  and the parameter structures `nvenc/mod.rs` fills in, `--allowlist-var 'NVENCAPI_.*'`,
  `--opaque-type` for the HEVC, AV1 and other structures it never touches,
  `--default-enum-style consts --no-prepend-enum-name --with-derive-default
  --no-derive-debug --no-layout-tests --no-doc-comments`. The header's GUIDs and
  structure versions are macros and static data bindgen leaves out: those used are
  written out in `nvenc/mod.rs`. A newer header raises the driver version needed.
- `vaapi/sys.rs` and `amf/sys.rs` are made the same way, types and numbers only. libva:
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
- To try streaming without a second machine or windows popping up: run two copies of
  `target/debug/tincan` (with vite on :1420) on an `Xvfb` display with different
  `TINCAN_DATA_DIR`s, with `XDG_RUNTIME_DIR` pointed at an empty directory and
  `PULSE_SERVER=unix:/nonexistent` so they cannot open the real microphone and speakers
  and howl at each other. Seed the two identities and their chatroom first with
  `tincan-dev` and `curl`. `xdotool` clicks and `ffmpeg -f x11grab` screenshots do the rest;
  a window marked `_NET_WM_STATE_FULLSCREEN` with `xprop` stands in for a game.
- **No `title` attributes and no `<select>`.** WebKitGTK draws both as separate system
  windows, and Steam's game mode (gamescope) treats a new window as the app's window and
  rearranges the screen. Use `data-tip` (shown by `Tips` in `ui.tsx`) and `Picker`.
- In Steam's game mode (`tv.rs`, detected by `GAMESCOPE_WAYLAND_DISPLAY` or
  `XDG_CURRENT_DESKTOP=gamescope`) the window goes fullscreen, the webview is zoomed so the
  layout is always about 800 px tall whatever the screen's resolution, and there is no tray:
  closing quits. Written from friends' reports; never run on a Steam Machine by us.
- "Add a chatroom" asks create or join first and then shows one field. An invite code typed
  as the name of a new chatroom is joined instead (people did this).
- Don't use `pkill -f` with a pattern that also appears in the command line running it.
- The key picture (`KeyArt` in `ui.tsx`) is drawn from the person's ID alone: 64 bits pick
  the mirrored 8×8 pattern, four more bytes the colours. Changing how it is drawn changes
  everyone's picture, which defeats its purpose; treat it as frozen.
- Narrow layout: at 860 px the member list, and at 700 px the rail and sidebar, become panels
  that slide over the conversation (`pane` in the store). The desktop window cannot get that
  narrow; this is for phones and the browser.
- UI look: own palette (warm amber accent on dark ink). Dark is the default regardless of the
  system setting; Settings can switch to light (`data-theme` on `<html>`, stored in `localStorage`),
  all colours through CSS variables in `styles.css`. Keep it distinct rather than copying
  Discord's visuals.

## Packaging and releases

- **The version lives only in `package.json`**; `tauri.conf.json` points at it
  (`"version": "../package.json"`). The Cargo crate versions are not used for releases.
- `.github/workflows/release.yml` runs on pushes to `main` that touch `package.json` (or by
  hand). If no published release `vX.Y.Z` exists for the current version it builds all
  platforms into a draft release with `tauri-apps/tauri-action`, then a final job publishes it
  only after every platform succeeded. Release with `npm version patch && git push --follow-tags`.
  The tag has to be pushed with the commit: without it the build finishes and then fails at
  "create a release" with *Resource not accessible by integration* (this happened with 0.2.0).
- Node 24 everywhere: `.nvmrc`, `node-version` in the workflows, and action versions that
  themselves run on Node 24.
- Targets: Windows NSIS installer (per-user, no admin), macOS universal `.dmg`, Linux
  AppImage + `.deb` + `.rpm` built on Ubuntu 22.04 for older-glibc compatibility. The AppImage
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
  installing ends the app, so it must not happen unprompted). Commands: `app_info`,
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
- Backup: the manifest lets Android back up `tincan.db` (keys and history, not `images/`)
  to the person's Google account, only where the backup is encrypted with the screen lock
  (`res/xml/data_extraction_rules.xml`, and `backup_rules.xml` for Android 11 and
  earlier). Phone-to-phone transfer is excluded: an old phone that still works should link
  the new one instead. Never seen to back up or restore. Two things a restore can do that
  nothing guards against: bring back a device whose original is still in use (two devices
  with one key), and bring back a log older than what peers hold of it, so that anything
  written before the first sync reuses sequence numbers and is ignored by everyone else.
- `tauri-plugin-updater` is a desktop-only dependency. On mobile `update_mobile.rs` stands in
  for `update.rs` with the same three commands, so the window's code does not differ.
- Build with the Android SDK, an NDK and a JDK installed, and the Rust Android targets added:

  ```
  export ANDROID_HOME=... NDK_HOME=$ANDROID_HOME/ndk/<version> JAVA_HOME=...
  export ANDROID_NDK_ROOT=$NDK_HOME          # CMake needs this to cross-compile Opus
  export CMAKE_POLICY_VERSION_MINIMUM=3.5
  npx tauri android build --debug --apk --target aarch64
  ```

  This has produced a debug APK on Linux (NDK 27). It has never been installed or run, so
  whether audio, the file picker and the layout behave on a real phone is unknown. The
  release workflow does not build it.

## Testing

- `crates/core/tests/e2e.rs` is the main safety net: join approval and denial, sync both ways,
  member-to-member sync with the owner offline, catch-up after restart, renames, voice frames
  reaching only the same channel, mute, remove and re-admit; images arriving, including from
  a member with the owner gone; linking devices in both directions, automatic admission,
  rename and room list sync between devices, and removing a person with two devices; the
  posting limit, ignoring and un-ignoring, remove-and-delete, declined and paused requests,
  a replaced invite code; owner actions from a linked device, with the device the room was made
  on both running and gone, the linked device taking join requests meanwhile and handing
  them back; a room log split between two owner devices and repaired; the password; held images and previews; seven data-saver devices as a partial
  mesh, with voice presence and audio across it. Add to it when changing the protocol or
  the reducer.
- `crates/audio` unit tests cover the codec round trip with packet loss, DTX, mixing range and
  the resampler.
- `crates/video` unit tests cover the colours and scaling of the conversion and an encode
  and decode round trip, with and without slices; and, only on a machine whose graphics
  card has an encoder (they pass saying so otherwise, as on CI): the same round trip on
  the card, the card's own colour conversion, and overlapped encoding; and the stream
  headers written for VA-API (that our decoder takes them, not that a driver does); and that
  the check an untried card's encoder must pass lets working encoders through and stops
  pictures that are blank, moved or have their colours swapped. `showing_a_screen` in `e2e.rs` covers the
  transport: who may watch, key frames first, a viewer who falls behind, stopping.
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

## Not built yet

- A finished phone app. See *Android* under Packaging: a debug APK builds, but has never
  been run on a device. Still missing: an in-app scanner for the link QR code (the phone's
  own camera app can read it, then paste), a release build and signing, anything for iOS.
  A phone app cannot stay connected in the background, and with no server there is nothing
  to send it a push notification.
- Unlinking a device. A lost phone keeps the profile key; the only remedy today is for room
  owners to remove the person and for them to start a new profile.
- Files other than images. Images are sent whole, 8 MB at most (the UI scales down anything
  over 16 megapixels first).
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
