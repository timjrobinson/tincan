import { createContext, useContext, useState } from "react";
import { LinkForm } from "./dialogs";
import { type ChannelKind, type Room } from "./api";
import { Chat } from "./Chat";
import { Dialogs } from "./dialogs";
import { Members } from "./Members";
import { Sidebar } from "./Sidebar";
import { roomUnread, run, selectRoom, setPane, useStore } from "./store";
import { hueOf, Icon, initials, Tips } from "./ui";

export type Dialog =
  | { kind: "add" }
  | { kind: "invite"; room: string; fresh?: boolean }
  | { kind: "settings" }
  | { kind: "device" }
  | { kind: "channel"; room: string; channelKind: ChannelKind }
  | { kind: "leave"; room: string }
  | { kind: "remove"; room: string; member: string; name: string };

const DialogContext = createContext<(d: Dialog | null) => void>(() => {});
export const useDialog = () => useContext(DialogContext);

export function App() {
  const ready = useStore((s) => s.ready);
  const failed = useStore((s) => s.failed);
  const name = useStore((s) => s.me.name);
  const toasts = useStore((s) => s.toasts);
  const [dialog, setDialog] = useState<Dialog | null>(null);

  let body;
  if (failed) {
    body = (
      <div className="splash">
        <h1>Tincan could not start</h1>
        <p>{failed}</p>
      </div>
    );
  } else if (!ready) {
    body = (
      <div className="splash">
        <div className="pulse" />
        <p>Connecting to the network…</p>
      </div>
    );
  } else if (!name) {
    body = <Welcome />;
  } else {
    body = <Shell />;
  }

  return (
    <DialogContext.Provider value={setDialog}>
      {body}
      {ready && name && <Dialogs dialog={dialog} />}
      <Tips />
      <div className="toasts" role="status">
        {toasts.map((t) => (
          <div key={t.id} className={`toast ${t.kind}`}>
            {t.text}
          </div>
        ))}
      </div>
    </DialogContext.Provider>
  );
}

function Welcome() {
  const [linking, setLinking] = useState(false);
  return (
    <div className="splash">
      <div className="welcome">
        <div className="mark">
          <Icon name={linking ? "devices" : "lock"} size={26} />
        </div>
        {linking ? (
          <>
            <h1>Add this device</h1>
            <p>
              On a device where you already use Tincan, open <em>Settings</em>, choose{" "}
              <em>Add a device</em>, and enter the code it shows here. Your name and chatrooms
              follow.
            </p>
            <LinkForm />
            <button className="ghost" onClick={() => setLinking(false)}>
              I am new here
            </button>
          </>
        ) : (
          <>
            <h1>Welcome to Tincan</h1>
            <p>
              Private chatrooms for you and your friends. There is no server and no account:
              messages and voice go straight between the people in the room.
            </p>
            <NameForm submitLabel="Get started" />
            <button className="ghost" onClick={() => setLinking(true)}>
              I already use Tincan on another device
            </button>
          </>
        )}
      </div>
    </div>
  );
}

export function NameForm({
  submitLabel,
  onDone,
}: {
  submitLabel: string;
  onDone?: () => void;
}) {
  const current = useStore((s) => s.me.name);
  const [name, setName] = useState(current ?? "");
  const [busy, setBusy] = useState(false);
  return (
    <form
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        await run("set_name", { name });
        setBusy(false);
        onDone?.();
      }}
    >
      <label>
        Your name
        <input
          value={name}
          onChange={(e) => setName(e.target.value)}
          maxLength={32}
          placeholder="What should your friends see?"
          autoFocus
        />
      </label>
      <div className="actions">
        <button className="primary" disabled={busy || !name.trim()}>
          {submitLabel}
        </button>
      </div>
    </form>
  );
}

function Shell() {
  const rooms = useStore((s) => s.rooms);
  const roomId = useStore((s) => s.roomId);
  const room = roomId ? rooms[roomId] : undefined;
  const openDialog = useDialog();
  const pane = useStore((s) => s.pane);
  const list = Object.values(rooms).sort((a, b) =>
    a.name.localeCompare(b.name, undefined, { sensitivity: "base" }),
  );

  return (
    <div
      className={`shell${room?.status === "joined" ? "" : " no-members"}${pane ? ` show-${pane}` : ""}`}
    >
      {pane && <div className="pane-scrim" onClick={() => setPane(null)} />}
      {room?.status !== "joined" && (
        <button
          className="ghost icon-btn only-narrow floating"
          onClick={() => setPane("nav")}
          aria-label="Chatrooms"
        >
          <Icon name="menu" size={20} />
        </button>
      )}
      <nav className="rail" aria-label="Chatrooms">
        {list.map((r) => (
          <RailButton key={r.id} room={r} active={r.id === roomId} />
        ))}
        <button
          className="rail-btn add"
          onClick={() => openDialog({ kind: "add" })}
          data-tip="Add a chatroom"
          aria-label="Add a chatroom"
        >
          <Icon name="plus" size={22} />
        </button>
      </nav>
      <Sidebar room={room} />
      {room ? room.status === "joined" ? <Chat room={room} /> : <Waiting room={room} /> : <Empty />}
      {room?.status === "joined" && <Members room={room} />}
    </div>
  );
}

function RailButton({ room, active }: { room: Room; active: boolean }) {
  const unread = useStore((s) => roomUnread(s, room));
  const requests = room.join_requests.length;
  const waiting = room.status !== "joined";
  return (
    <button
      className={`rail-btn${active ? " active" : ""}${waiting ? " waiting" : ""}`}
      style={{ "--hue": hueOf(room.id) } as React.CSSProperties}
      onClick={() => selectRoom(room.id)}
      data-tip={room.name}
      aria-label={room.name}
      aria-current={active}
    >
      {waiting ? <Icon name="clock" size={20} /> : initials(room.name)}
      {requests > 0 ? (
        <span className="badge" aria-label={`${requests} join requests`}>
          {requests}
        </span>
      ) : (
        unread && !active && <span className="dot" aria-label="Unread messages" />
      )}
    </button>
  );
}

function Empty() {
  const openDialog = useDialog();
  return (
    <main className="center">
      <div className="mark">
        <Icon name="lock" size={26} />
      </div>
      <h1>No chatrooms yet</h1>
      <p>Create one and send the invite code to your friends, or paste a code someone sent you.</p>
      <button className="primary" onClick={() => openDialog({ kind: "add" })}>
        Add a chatroom
      </button>
    </main>
  );
}

function Waiting({ room }: { room: Room }) {
  const openDialog = useDialog();
  const linked = useStore((s) => s.me.devices > 1);
  const text = {
    pending: linked
      ? [
          "Waiting for the owner",
          "A chatroom you are in on another device lets this one in by itself, the next time its owner is online. Otherwise the owner has been asked to approve you. Tincan keeps trying.",
        ]
      : [
          "Waiting for approval",
          "Your request has been sent. You will be let in as soon as the owner of this chatroom approves it. If they are offline, Tincan keeps trying.",
        ],
    denied: ["Request declined", "The owner of this chatroom declined your request to join."],
    removed: ["You were removed", "The owner removed you from this chatroom."],
    joined: ["", ""],
  }[room.status];
  return (
    <main className="center">
      <div className="mark">
        <Icon name={room.status === "pending" ? "clock" : "lock"} size={26} />
      </div>
      <h1>{text[0]}</h1>
      <p>{text[1]}</p>
      <button onClick={() => openDialog({ kind: "leave", room: room.id })}>
        {room.status === "pending" ? "Cancel request" : "Remove from list"}
      </button>
    </main>
  );
}
