# Tincan

Private, peer to peer chatrooms for your group chat. No account, and no server that holds
your messages: text, voice and pictures go straight between the people in the room, over
[iroh](https://iroh.computer). (What "no server" does and does not mean is under
[How it works](#how-it-works).)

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

**Android** (8 or later, 64-bit ARM): download `Tincan_x.y.z_android_arm64.apk` on the phone
and open it; Android asks once to allow your browser to install apps. The phone app is new
and little tried. It does not update itself (install the next version over it), and it
only stays connected while it is open. To be the same person as on your computer, use
*Settings → Add a device* there and enter the code on the phone's first screen. It asks for
the microphone when it first starts.

On a computer, closing the window does not quit Tincan: it stays in the tray so messages and voice keep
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

- **You** are a key, made on first launch. Each of your devices has a key of its own as
  well, which is what signs its messages and what other devices dial.
- **A chatroom** is another iroh key, made by whoever creates it. Its public half is the invite
  code. The creator's app keeps the secret half and listens at that address for join requests.
- **Joining**: paste the code, and your app connects to the room's address and asks. The owner
  approves, which signs an admission for you with the room key. That signed admission is your
  proof of membership, and shows up in #general as "joined".
- **Messages** are events signed by the device that wrote them. Each member keeps a full
  copy of the room and connects directly to every other member who is online; on connecting,
  two members compare what they have and send each other the difference. In a chatroom of more
  than about a dozen devices each one connects to a dozen of the others, picked at random,
  and passes on what it receives. Members only talk to peers who can show an admission signed
  by the room key, so the owner being offline stops new joins but not chat.
- **Voice** is Opus audio sent as QUIC datagrams over member connections, directly to
  everyone in the same voice channel whatever the size of the chatroom, and mixed on arrival.
  Fine for the ten or so people this is built for. The speakers and microphone can be chosen
  in Settings.
- **Showing your screen**: in a voice channel, the screen button sends your screen to whoever
  in the channel chooses to watch (click the name marked *Live*, then *Watch stream*). When a
  game is in full screen a *Stream …* button appears above it. It is H.264, encoded by
  the graphics card where that is an NVIDIA one (4K at 60 frames a second then takes a
  fraction of one processor core) or an AMD one (written without such a card to try it
  on: the app checks the card's output when it first streams and falls back to software
  if it is not right), and in software otherwise; once someone is watching, the app says
  under *Live* which of these it is, and why if the card was passed over. It takes about
  6 Mbit/s for 1080p at 60 frames a second, 17 for 4K, to each person watching, and
  nothing while nobody watches. Sending works on Windows (not yet tried on a real machine)
  and on Linux under X11; watching needs a webview that can decode H.264 itself (WebCodecs),
  and the app says so where it cannot. The game's sound is not sent.

- **Pictures** are named in the room's log by their hash, and each member's app fetches the
  file from any other member who has it. Big ones, and more than a day's worth from one
  person, wait until you ask for them. What a camera or an editor wrote into the file
  about the picture (where it was taken, with what, when) is taken out before it is sent.
- **Limits**: one member cannot bury the rest. Each app takes only so much from any one peer,
  you can ignore a person, and the owner can remove someone together with everything they
  wrote, decline a request for good, pause requests and replace the invite code. *Data saver*
  in Settings is for phones: fewer connections, small downloads, and only the chatroom you
  are looking at stays connected (the others wake for a moment every quarter of an hour).
- **Several devices**: in *Settings → Add a device* any device shows a one-time code; a fresh
  install that enters it becomes the same person. The code hands over everything: a device
  linked with it can link further devices and act as you everywhere, and there is no taking
  that back yet, so treat the code like a password. Owners' apps let a known person's new
  device into their chatrooms without asking, and your devices keep your name and list of
  chatrooms the same between them.
- **Your own chatrooms on several devices**: approving and declining people, removing someone
  and adding channels work from any of your devices, and another of them takes join requests
  while the one the chatroom was made on is off. Replacing the invite code, pausing requests
  and deleting the chatroom stay with the device it was made on.
- **Key pictures**: rest the pointer on a name to see a picture drawn from that person's key,
  the same on all of their devices. A different person with the same name has a different
  picture. A device shows under a person's name and picture only once it has proved, with
  that person's key, that it is theirs.

Under the hood these are three small protocols on iroh connections: one for asking to join,
one between members of a chatroom (sync, voice, pictures, a shown screen), and one between
the devices of one person.

**What "no server" means.** Nothing of yours is stored anywhere but on the members' own
devices, and there is nobody to sign up with. Connections are encrypted end to end by iroh
(QUIC), between keys only the two devices hold. Two things do involve servers that are not
yours: with the default settings iroh uses n0's public servers to help devices find each
other, and to relay traffic, still encrypted, when a direct connection cannot be made. Those
servers see which devices talk to which and how much, not what is said. And every member of a
chatroom holds a copy of it: removing someone does not take back what they already received.
The optional password (*Settings → Security*) protects the keys on your device; the message
history and pictures on disk are not encrypted.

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

    cargo test                                   # core, audio and video, no system packages needed
    npm test                                     # the interface
    cargo run -p tincan-dev -- --data-dir /tmp/alice --port 4711   # after `npm run build`
    cargo run -p tincan-audio --features device --example mic-check
    cargo run --release -p tincan-video --features device --example screen-check

The last two open the real microphone and speakers, and the real screen and encoder, for
three seconds and say what they found: the thing to run when sound or showing a screen
misbehaves on some computer.

## Not there yet

- A finished phone app. The Android download is new and little tried, does not update
  itself, cannot stay connected in the background or notify you, and has no scanner for
  the link code. Nothing for iPhone.
- Removing one device from your profile (for example a lost phone).
- Sending files other than images.
- Notifications, message editing and deletion.
- Push to talk, echo cancellation (use headphones).
- Handing a chatroom to another person. And of your own devices, only the one a chatroom was
  made on can replace its invite code, pause requests or delete it.
- A removed member keeps what they already received.

## Status and security

Tincan is early software. The design keeps your chats off any server, but the code has not had
an independent security review, so do not rely on it yet where a mistake would be costly. If
you find a security problem, please report it privately through the repository's *Security* tab
(*Report a vulnerability*) rather than a public issue.

## Contributing

Issues and pull requests are welcome. Before sending a change, run `cargo fmt --all`,
`cargo test`, `cargo clippy --all-targets`, `npm run lint`, `npm test` and `npm run build`;
the *Check* workflow runs the same on Linux, Windows and macOS. The interface's copy of
the core's types (`src/api/core.gen.ts`) is written from the Rust code; `cargo test` says
how to write it again when it is out of date. `CLAUDE.md` describes the protocol, the
code layout and the conventions in more detail.

## License

[MIT](LICENSE)
