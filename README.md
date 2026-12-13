# Tincan

Private, peer to peer chatrooms for your group chat. No server, no account: text, voice and
pictures go straight between the people in the room, over [iroh](https://iroh.computer).

Website: <https://timjrobinson.github.io/tincan/>

![The Tincan window: chatrooms down the left, a conversation with a picture in the middle, members on the right.](site/screenshot.png)

## Installing

Download the latest release from the [Releases page](https://github.com/timjrobinson/tincan/releases/latest).

**Windows**: run `Tincan_x.y.z_x64-setup.exe`. It installs for your user only, with no
administrator prompt. The installer is not code signed yet, so Windows shows "Windows protected
your PC": choose *More info*, then *Run anyway*. If Windows Firewall asks, allow access so
friends can connect to you directly.

**Mac**: open `Tincan_x.y.z_universal.dmg` and drag Tincan to Applications. One download covers
Apple Silicon and Intel. Until releases are signed with an Apple Developer ID, the first launch
is blocked: open *System Settings → Privacy & Security* and click *Open Anyway*. macOS asks for
microphone access the first time you join a voice channel.

**Steam Machine and Steam Deck**: switch to Desktop Mode, download
`Tincan_x.y.z_amd64.AppImage`, then right-click it → *Properties* → *Permissions* → tick *Is
executable*, and double-click to run. To launch it from Gaming Mode, right-click the file and
choose *Add to Steam*.

**Other Linux**: the same AppImage works anywhere; there is also a `.deb` for Debian and
Ubuntu and an `.rpm` for Fedora.

Closing the window does not quit Tincan: it stays in the tray so messages and voice keep
going. Use the tray icon to open it again or to quit. If your desktop shows no tray icons,
start Tincan again and the window comes back.

## Building from source

Linux needs a few system packages first:

    sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
        librsvg2-dev libxdo-dev libasound2-dev cmake nasm

(`nasm` is optional on every system, but without it the video encoder is built without its
assembly and showing your screen takes several times the processor.)

Then:

    npm install
    npm run tauri dev      # run the desktop app
    npm run tauri build    # build installers for the platform you are on

To try two people on one computer, give the second one its own identity:

    TINCAN_DATA_DIR=/tmp/tincan-bob npm run tauri dev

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
- **Showing your screen**: in a voice channel, the screen button sends your screen to whoever
  in the channel chooses to watch (click the name marked *Live*, then *Watch stream*). When a
  game is in full screen a *Stream …* button appears above it. It is H.264, encoded by
  the graphics card where that is an NVIDIA one (4K at 60 frames a second then takes a
  fraction of one processor core) or an AMD one (written without such a card to try it
  on: the app checks the card's output when it first streams and falls back to software
  if it is not right), and in software otherwise: about 6 Mbit/s for 1080p at
  60 frames a second, 17 for 4K, to each person watching, and nothing while nobody
  watches. Sending works on Windows (not yet tried on a real machine)
  and on Linux under X11; watching works wherever the app runs. The game's sound is not
  sent.

- **Pictures** are named in the room's log by their hash, and each member's app fetches the
  file from any other member who has it. Big ones, and more than a day's worth from one
  person, wait until you ask for them.
- **Limits**: one member cannot bury the rest. Each app takes only so much from any one peer,
  you can ignore a person, and the owner can remove someone together with everything they
  wrote, decline a request for good, pause requests and replace the invite code. *Data saver*
  in Settings is for phones: fewer connections, small downloads, and only the chatroom you
  are looking at stays connected.
- **Several devices**: in *Settings → Add a device* any device shows a one-time code; a fresh
  install that enters it becomes the same person. Owners' apps let a known person's new
  device into their chatrooms without asking, and your devices keep your name and list of
  chatrooms the same between them.
- **Key pictures**: rest the pointer on a name to see a picture drawn from the key that signs
  that person's messages. A different person with the same name has a different picture.

Connections are end to end encrypted by iroh (QUIC). With the default settings iroh uses n0's
public servers to help peers find each other and to relay traffic, still encrypted, when a
direct connection cannot be made.

## Layout

| Path | What |
| --- | --- |
| `crates/core` | Identity, rooms, the event log, sync, join approval, voice transport. No UI. |
| `crates/audio` | Opus, jitter buffer, mixer; microphone and speakers behind the `device` feature. |
| `crates/video` | Showing a screen: scaling, H.264; screen capture and noticing a game behind the `device` feature. |
| `src-tauri` | The desktop app. |
| `src` | The interface (React). |
| `crates/devserver` | The same core and interface in a browser tab, without audio, for development. |
| `site` | The website, published to GitHub Pages when it changes on `main`. |

    cargo test                                   # core and audio, no system packages needed
    cargo run -p tincan-dev -- --data-dir /tmp/alice --port 4711   # after `npm run build`
    cargo run -p tincan-audio --features device --example mic-check

## Not there yet

- Phone apps: the pieces they need are in (linked devices, a layout for small screens) and
  an Android build compiles (`npx tauri android build`, see `CLAUDE.md`), but it is untested
  on a real phone and there is no download yet. Nothing for iPhone.
- Removing one device from your profile (for example a lost phone).
- Sending files other than images.
- Notifications, message editing and deletion.
- Choosing audio devices, push to talk, echo cancellation (use headphones).
- Moving a chatroom's ownership to another device: you can only approve people and manage
  the chatroom on the device that created it.
- A removed member keeps what they already received.

## Status and security

Tincan is early software. The design keeps your chats off any server, but the code has not had
an independent security review, so do not rely on it yet where a mistake would be costly. If
you find a security problem, please report it privately through the repository's *Security* tab
(*Report a vulnerability*) rather than a public issue.

## Contributing

Issues and pull requests are welcome. Before sending a change, run `cargo test`,
`cargo clippy --all-targets` and `npm run build`. `CLAUDE.md` describes the protocol, the code
layout and the conventions in more detail.

## License

[MIT](LICENSE)
