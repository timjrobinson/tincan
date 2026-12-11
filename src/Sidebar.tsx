import { useRef, useState } from "react";
import { copyText, installUpdate, inTauri, type Room, type VoiceParticipant } from "./api";
import { useDialog } from "./App";
import {
  currentChannel,
  isUnread,
  run,
  selectChannel,
  showScreen,
  stopShowing,
  stopWatching,
  toast,
  toggleRoomMuted,
  useStore,
  watchStream,
} from "./store";
import { Volume } from "./Members";
import { Avatar, Icon, shortId, useDismiss, Who } from "./ui";

export function Sidebar({ room }: { room: Room | undefined }) {
  return (
    <aside className="sidebar">
      {room ? <RoomHeader room={room} /> : <header className="room-header static">Tincan</header>}
      <div className="channels">{room?.status === "joined" && <Channels room={room} />}</div>
      <VoiceBar />
      <UpdateBar />
      <UserPanel />
    </aside>
  );
}

function RoomHeader({ room }: { room: Room }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const openDialog = useDialog();
  const muted = useStore((s) => s.settings.muted_rooms.includes(room.id));
  useDismiss(open, ref, () => setOpen(false));
  const pick = (fn: () => void) => () => {
    setOpen(false);
    fn();
  };
  return (
    <div className="room-menu" ref={ref}>
      <button className="room-header" onClick={() => setOpen(!open)} aria-expanded={open}>
        <span>{room.name}</span>
        {muted && <Icon name="bell-off" size={15} />}
        <Icon name="chevron" size={16} />
      </button>
      {open && (
        <div className="menu" role="menu">
          {room.status === "joined" && (
            <button role="menuitem" onClick={pick(() => openDialog({ kind: "invite", room: room.id }))}>
              Invite people
            </button>
          )}
          {room.status === "joined" && (
            <button role="menuitem" onClick={pick(() => void toggleRoomMuted(room.id))}>
              {muted ? "Show unread messages" : "Stop showing unread messages"}
            </button>
          )}
          {room.mine && (
            <>
              <button
                role="menuitem"
                onClick={pick(() => openDialog({ kind: "channel", room: room.id, channelKind: "text" }))}
              >
                Add text channel
              </button>
              <button
                role="menuitem"
                onClick={pick(() => openDialog({ kind: "channel", room: room.id, channelKind: "voice" }))}
              >
                Add voice channel
              </button>
            </>
          )}
          {room.mine && !room.is_owner ? (
            <p className="menu-note">
              You made this chatroom on another of your devices. Its invite code is managed there,
              and deleting it is done there.
            </p>
          ) : (
            <button
              role="menuitem"
              className="danger"
              onClick={pick(() => openDialog({ kind: "leave", room: room.id }))}
            >
              {room.is_owner ? "Delete chatroom" : "Leave chatroom"}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

function Channels({ room }: { room: Room }) {
  const current = useStore(currentChannel);
  const voice = useStore((s) => s.voice);
  const speaking = useStore((s) => s.speaking);
  const me = useStore((s) => s.me.id);
  const ignored = useStore((s) => s.settings.ignored);
  const unread = useStore((s) =>
    room.channels
      .filter((c) => c.kind === "text" && isUnread(s, room.id, c.id))
      .map((c) => c.id)
      .join(","),
  );
  const openDialog = useDialog();
  const names = new Map(room.members.map((m) => [m.id, m.name]));
  const section = (kind: "text" | "voice", label: string) => (
    <div className="section-title">
      <span>{label}</span>
      {room.mine && (
        <button
          className="ghost icon-btn small"
          onClick={() => openDialog({ kind: "channel", room: room.id, channelKind: kind })}
          aria-label={`Add ${kind} channel`}
          data-tip={`Add ${kind} channel`}
        >
          <Icon name="plus" size={14} />
        </button>
      )}
    </div>
  );
  return (
    <>
      {section("text", "Text channels")}
      {room.channels
        .filter((c) => c.kind === "text")
        .map((c) => (
          <button
            key={c.id}
            className={`channel${c.id === current ? " active" : ""}${
              unread.split(",").includes(String(c.id)) && c.id !== current ? " unread" : ""
            }`}
            onClick={() => selectChannel(room.id, c.id)}
          >
            <Icon name="hash" size={17} />
            <span>{c.name}</span>
          </button>
        ))}
      {section("voice", "Voice channels")}
      {room.channels
        .filter((c) => c.kind === "voice")
        .map((c) => {
          const here = voice?.room === room.id && voice.channel === c.id;
          const people = room.voice.filter((v) => v.channel === c.id);
          return (
            <div key={c.id}>
              <button
                className={`channel${here ? " active" : ""}`}
                onClick={() => !here && run("voice_join", { room: room.id, channel: c.id })}
                data-tip={here ? "You are in this channel" : "Join voice channel"}
              >
                <Icon name="speaker" size={17} />
                <span>{c.name}</span>
              </button>
              {people.length > 0 && (
                <ul className="voice-people">
                  {people.map((p) => {
                    const name = names.get(p.member) ?? shortId(p.member);
                    const who = (
                      <>
                        <Avatar
                          id={p.member}
                          name={name}
                          size={22}
                          speaking={!!speaking[p.id] && !p.muted}
                        />
                        <span>{name}</span>
                      </>
                    );
                    return (
                      <li key={p.id}>
                        {p.stream !== null ? (
                          // No key picture on resting here: it would cover the menu.
                          <LiveMenu room={room.id} person={p} name={name} here={here}>
                            {who}
                          </LiveMenu>
                        ) : (
                          <Who id={p.member} name={name} className="voice-who">
                            {who}
                          </Who>
                        )}
                        {p.muted && <Icon name="mic-off" size={14} />}
                        {inTauri && p.member !== me && !ignored.includes(p.member) && (
                          <VoiceVolume person={p.member} name={name} />
                        )}
                      </li>
                    );
                  })}
                </ul>
              )}
            </div>
          );
        })}
    </>
  );
}

/// Someone in a voice channel who is showing their screen: their name opens what can be
/// done about it.
function LiveMenu({
  room,
  person,
  name,
  here,
  children,
}: {
  room: string;
  person: VoiceParticipant;
  name: string;
  here: boolean;
  children: React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const mine = useStore((s) => s.me.device === person.id);
  const watching = useStore((s) => s.watching?.device === person.id);
  useDismiss(open, ref, () => setOpen(false));
  const pick = (fn: () => void) => () => {
    setOpen(false);
    fn();
  };
  return (
    <div className="live-menu" ref={ref}>
      <button
        className="live-name"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        aria-label={`${name} is showing their screen`}
      >
        {children}
        <span className="live-badge">Live</span>
      </button>
      {open && (
        <div className="menu" role="menu">
          {person.stream && <p className="menu-note">{person.stream}</p>}
          {mine ? (
            <button role="menuitem" onClick={pick(() => void stopShowing())}>
              Stop showing your screen
            </button>
          ) : watching ? (
            <button role="menuitem" onClick={pick(stopWatching)}>
              Stop watching
            </button>
          ) : here && inTauri ? (
            <button role="menuitem" onClick={pick(() => watchStream(room, person.id))}>
              Watch stream
            </button>
          ) : (
            <p className="menu-note">
              {inTauri
                ? "Join this voice channel to watch."
                : "Streams only play in the Tincan app."}
            </p>
          )}
        </div>
      )}
    </div>
  );
}

/// The volume of one person in a voice channel, next to their name where it is looked for.
function VoiceVolume({ person, name }: { person: string; name: string }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const changed = useStore((s) => (s.settings.volumes[person] ?? 100) !== 100);
  useDismiss(open, ref, () => setOpen(false));
  return (
    <div className="voice-volume" ref={ref}>
      <button
        className={`ghost icon-btn small${changed ? " on" : ""}`}
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        aria-label={`Volume of ${name}`}
        data-tip="Volume"
      >
        <Icon name="sliders" size={14} />
      </button>
      {open && (
        <div className="menu">
          <Volume person={person} />
        </div>
      )}
    </div>
  );
}

function VoiceBar() {
  const voice = useStore((s) => s.voice);
  const room = useStore((s) => (s.voice ? s.rooms[s.voice.room] : undefined));
  const screens = useStore((s) => s.screens);
  const [picking, setPicking] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(picking, ref, () => setPicking(false));
  if (!voice || !room) return null;
  const channel = room.channels.find((c) => c.id === voice.channel);
  const showing = voice.stream !== null;
  const game = screens.supported && !showing ? screens.game : null;
  const watchers = voice.viewers.map((id) => room.members.find((m) => m.id === id)?.name ?? shortId(id));
  const screenButton = () => {
    if (showing) void stopShowing();
    else if (screens.sources.length > 1) setPicking(!picking);
    else void showScreen();
  };
  return (
    <div className="voice-dock" ref={ref}>
      {game && (
        <button
          className="primary small game-offer"
          onClick={() => showScreen(game.source, game.title)}
          data-tip="Shows the screen it is on to this voice channel"
        >
          <Icon name="screen" size={16} />
          <span>Stream {game.title}</span>
        </button>
      )}
      {showing && (
        <div className="showing" data-tip={watchers.length ? `Watching: ${watchers.join(", ")}` : undefined}>
          <span className="live-badge">Live</span>
          <span className="showing-title">{voice.stream || "Your screen"}</span>
          <span className="showing-count">
            {watchers.length === 0 ? "Nobody watching" : `${watchers.length} watching`}
          </span>
        </div>
      )}
      {picking && (
        <div className="menu screens" role="menu">
          {screens.sources.map((s) => (
            <button
              key={s.id}
              role="menuitem"
              onClick={() => {
                setPicking(false);
                void showScreen(s.id);
              }}
            >
              {s.name} · {s.width}×{s.height}
              {s.primary ? " · main" : ""}
            </button>
          ))}
        </div>
      )}
    <div className="voice-bar">
      <div className="voice-info">
        <strong>Voice connected</strong>
        <span>
          {channel?.name} · {room.name}
        </span>
        {!inTauri && <span className="hint">Presence only: no audio in the browser dev client</span>}
      </div>
      {screens.supported && (
        <button
          className={`ghost icon-btn${showing ? " live" : ""}`}
          onClick={screenButton}
          aria-label={showing ? "Stop showing your screen" : "Show your screen"}
          aria-pressed={showing}
          data-tip={showing ? "Stop showing your screen" : "Show your screen"}
        >
          <Icon name="screen" />
        </button>
      )}
      <button
        className={`ghost icon-btn${voice.muted ? " on" : ""}`}
        onClick={() => run("voice_set_muted", { muted: !voice.muted })}
        aria-label={voice.muted ? "Unmute" : "Mute"}
        aria-pressed={voice.muted}
        data-tip={voice.muted ? "Unmute" : "Mute"}
      >
        <Icon name={voice.muted ? "mic-off" : "mic"} />
      </button>
      <button
        className="ghost icon-btn danger"
        onClick={() => run("voice_leave")}
        aria-label="Leave voice"
        data-tip="Leave voice"
      >
        <Icon name="hangup" />
      </button>
    </div>
    </div>
  );
}

export function UpdateBar() {
  const ready = useStore((s) => s.app?.update_ready);
  if (!ready) return null;
  return (
    <div className="update-bar">
      <span>Version {ready} is ready</span>
      <button
        className="primary small"
        onClick={() => installUpdate().catch((err) => toast(err instanceof Error ? err.message : String(err)))}
      >
        Restart to update
      </button>
    </div>
  );
}

function UserPanel() {
  const me = useStore((s) => s.me);
  const openDialog = useDialog();
  const name = me.name ?? "";
  return (
    <div className="user-panel">
      <Who id={me.id} name={name} note="This is you">
        <Avatar id={me.id} name={name} size={32} />
      </Who>
      <button
        className="who"
        onClick={async () => {
          await copyText(me.id);
          toast("Your ID was copied", "info");
        }}
        data-tip="Copy your ID"
      >
        <strong>{name}</strong>
        <span>{shortId(me.id)}</span>
      </button>
      <button
        className="ghost icon-btn"
        onClick={() => openDialog({ kind: "settings" })}
        aria-label="Settings"
        data-tip="Settings"
      >
        <Icon name="gear" size={17} />
      </button>
    </div>
  );
}
