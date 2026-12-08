# OpenGC

Private, peer to peer chatrooms for your group chat. No server, no account: text and voice go
straight between the people in the room, over [iroh](https://iroh.computer).

## Running it

Linux needs a few system packages first:

    sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
        librsvg2-dev libxdo-dev libasound2-dev

Then:

    npm install
    npm run tauri dev      # run the desktop app
    npm run tauri build    # build installers

To try two people on one computer, give the second one its own identity:

    OPENGC_DATA_DIR=/tmp/opengc-bob npm run tauri dev

## How it works

- **You** are an iroh key, made on first launch.
- **A chatroom** is another iroh key, made by whoever creates it. Its public half is the invite
  code. The creator's app keeps the secret half and listens at that address for join requests.
- **Joining**: paste the code, and your app connects to the room's address and asks. The owner
  approves, which signs an admission for you with the room key. That signed admission is your
  proof of membership, and shows up in #general as "joined".
- **Messages** are events signed by their author. Each member keeps a full copy of the room and
  connects directly to every other member who is online; on connecting, two members compare
  what they have and send each other the difference. Members only talk to peers who can show
  an admission signed by the room key, so the owner being offline stops new joins but not chat.
- **Voice** is Opus audio sent as QUIC datagrams over those same member connections, to
  everyone in the same voice channel, and mixed on arrival. Fine for the ten or so people this
  is built for.

Connections are end to end encrypted by iroh (QUIC). With the default settings iroh uses n0's
public servers to help peers find each other and to relay traffic, still encrypted, when a
direct connection cannot be made.

## Layout

| Path | What |
| --- | --- |
| `crates/core` | Identity, rooms, the event log, sync, join approval, voice transport. No UI. |
| `crates/audio` | Opus, jitter buffer, mixer; microphone and speakers behind the `device` feature. |
| `src-tauri` | The desktop app. |
| `src` | The interface (React). |
| `crates/devserver` | The same core and interface in a browser tab, without audio, for development. |

    cargo test                                   # core and audio, no system packages needed
    cargo run -p opengc-dev -- --data-dir /tmp/alice --port 4711   # after `npm run build`
    cargo run -p opengc-audio --features device --example mic-check

## Not there yet

- Sending files and images.
- Notifications, message editing and deletion.
- Choosing audio devices, push to talk, echo cancellation (use headphones).
- Moving a chatroom's ownership, or your identity, to another computer.
- A removed member keeps what they already received.
