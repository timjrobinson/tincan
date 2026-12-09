import { useState, type ReactNode } from "react";
import { checkUpdate, copyText, installUpdate, type Room } from "./api";
import { useDialog, type Dialog } from "./App";
import { run, selectRoom, setTheme, toast, useStore, type Theme } from "./store";
import { Icon, Modal } from "./ui";

export function Dialogs({ dialog }: { dialog: Dialog | null }) {
  const open = useDialog();
  const rooms = useStore((s) => s.rooms);
  const close = () => open(null);
  if (!dialog) return null;
  switch (dialog.kind) {
    case "add":
      return <AddRoom onClose={close} />;
    case "invite": {
      const room = rooms[dialog.room];
      return room ? <Invite room={room} fresh={dialog.fresh} onClose={close} /> : null;
    }
    case "settings":
      return <Settings onClose={close} />;
    case "channel":
      return <NewChannel room={dialog.room} kind={dialog.channelKind} onClose={close} />;
    case "leave": {
      const room = rooms[dialog.room];
      if (!room) return null;
      const joined = room.status === "joined";
      const [title, text, action] = room.is_owner
        ? [
            `Delete ${room.name}?`,
            "This removes the chatroom and its history from this computer and closes the invite code, so nobody new can join. Members keep their own copies and can still talk to each other.",
            "Delete chatroom",
          ]
        : joined
          ? [
              `Leave ${room.name}?`,
              "This removes the chatroom and its history from this computer. To come back you will need to ask to join again.",
              "Leave chatroom",
            ]
          : ["Remove from your list?", "You can ask to join again later with the invite code.", "Remove"];
      return (
        <Confirm
          title={title}
          action={action}
          onClose={close}
          onConfirm={() => run("leave_room", { room: room.id })}
        >
          {text}
        </Confirm>
      );
    }
    case "remove":
      return (
        <Confirm
          title={`Remove ${dialog.name}?`}
          action="Remove"
          onClose={close}
          onConfirm={() => run("remove_member", { room: dialog.room, member: dialog.member })}
        >
          They will be disconnected and stop receiving new messages. What they already have stays
          on their computer. They can ask to join again.
        </Confirm>
      );
  }
}

function Confirm({
  title,
  action,
  children,
  onClose,
  onConfirm,
}: {
  title: string;
  action: string;
  children: ReactNode;
  onClose: () => void;
  onConfirm: () => Promise<unknown>;
}) {
  return (
    <Modal title={title} onClose={onClose}>
      <p>{children}</p>
      <div className="actions">
        <button onClick={onClose}>Cancel</button>
        <button
          className="danger-fill"
          onClick={async () => {
            await onConfirm();
            onClose();
          }}
        >
          {action}
        </button>
      </div>
    </Modal>
  );
}

function AddRoom({ onClose }: { onClose: () => void }) {
  const open = useDialog();
  const [tab, setTab] = useState<"create" | "join">("create");
  const [name, setName] = useState("");
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    if (tab === "create") {
      const room = await run<Room>("create_room", { name });
      if (room) {
        selectRoom(room.id);
        open({ kind: "invite", room: room.id, fresh: true });
      }
    } else {
      const room = await run<Room>("join_room", { code });
      if (room) {
        selectRoom(room.id);
        onClose();
      }
    }
    setBusy(false);
  };

  return (
    <Modal title="Add a chatroom" onClose={onClose}>
      <div className="tabs" role="tablist">
        <button role="tab" aria-selected={tab === "create"} onClick={() => setTab("create")}>
          Create
        </button>
        <button role="tab" aria-selected={tab === "join"} onClick={() => setTab("join")}>
          Join
        </button>
      </div>
      <form onSubmit={submit}>
        {tab === "create" ? (
          <>
            <p>
              Start a new chatroom. You get an invite code to give to your friends, and you approve
              everyone who asks to join.
            </p>
            <label>
              Chatroom name
              <input
                key="name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                maxLength={32}
                placeholder="The group chat"
                autoFocus
              />
            </label>
          </>
        ) : (
          <>
            <p>Paste the invite code a friend sent you. They will be asked to let you in.</p>
            <label>
              Invite code
              <input
                key="code"
                className="mono"
                value={code}
                onChange={(e) => setCode(e.target.value)}
                placeholder="64 letters and numbers"
                spellCheck={false}
                autoFocus
              />
            </label>
          </>
        )}
        <div className="actions">
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="primary" disabled={busy || !(tab === "create" ? name : code).trim()}>
            {tab === "create" ? "Create chatroom" : "Ask to join"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function Invite({ room, fresh, onClose }: { room: Room; fresh?: boolean; onClose: () => void }) {
  const [copied, setCopied] = useState(false);
  return (
    <Modal title={fresh ? `${room.name} is ready` : `Invite people to ${room.name}`} onClose={onClose}>
      <p>
        Send this code to the people you want here. When they paste it into Tincan,{" "}
        {room.is_owner ? "you get" : "the owner gets"} a request to approve. The code alone does not
        let anyone in.
      </p>
      <div className="code">
        <code>{room.id}</code>
        <button
          className="primary"
          onClick={async () => {
            await copyText(room.id);
            setCopied(true);
            setTimeout(() => setCopied(false), 2000);
          }}
        >
          <Icon name={copied ? "check" : "copy"} size={16} />
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      {room.is_owner && (
        <p className="note">
          People can only ask to join while Tincan is running on this computer, because the
          chatroom's address lives here.
        </p>
      )}
      <div className="actions">
        <button onClick={onClose}>Done</button>
      </div>
    </Modal>
  );
}

function NewChannel({
  room,
  kind,
  onClose,
}: {
  room: string;
  kind: "text" | "voice";
  onClose: () => void;
}) {
  const [name, setName] = useState("");
  return (
    <Modal title={`New ${kind} channel`} onClose={onClose}>
      <form
        onSubmit={async (e) => {
          e.preventDefault();
          const ok = await run("create_channel", { room, kind, name });
          if (ok !== undefined) onClose();
        }}
      >
        <label>
          Channel name
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            maxLength={32}
            placeholder={kind === "text" ? "memes" : "Gaming"}
            autoFocus
          />
        </label>
        <div className="actions">
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="primary" disabled={!name.trim()}>
            Create channel
          </button>
        </div>
      </form>
    </Modal>
  );
}

function Settings({ onClose }: { onClose: () => void }) {
  const current = useStore((s) => s.me.name) ?? "";
  const theme = useStore((s) => s.theme);
  const app = useStore((s) => s.app);
  const [name, setName] = useState(current);
  const [checking, setChecking] = useState(false);
  const [upToDate, setUpToDate] = useState(false);
  const changed = name.trim() !== current && name.trim() !== "";

  const check = async () => {
    setChecking(true);
    setUpToDate(false);
    try {
      // A new version, once downloaded, shows up through the store.
      setUpToDate((await checkUpdate()) === null);
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err));
    }
    setChecking(false);
  };

  return (
    <Modal title="Settings" onClose={onClose}>
      <div className="modal-body settings">
        <section>
          <h3>Your name</h3>
          <form
            className="row"
            onSubmit={(e) => {
              e.preventDefault();
              if (changed) void run("set_name", { name });
            }}
          >
            <input
              value={name}
              onChange={(e) => setName(e.target.value)}
              maxLength={32}
              aria-label="Your name"
            />
            <button className="primary" disabled={!changed}>
              Save
            </button>
          </form>
        </section>
        <section>
          <h3>Theme</h3>
          <div className="segmented" role="radiogroup" aria-label="Theme">
            {(["dark", "light"] as Theme[]).map((t) => (
              <button key={t} role="radio" aria-checked={theme === t} onClick={() => setTheme(t)}>
                {t === "dark" ? "Dark" : "Light"}
              </button>
            ))}
          </div>
        </section>
        {app && (
          <section>
            <h3>About</h3>
            <div className="row">
              <span>
                Tincan {app.version}
                {app.update_ready
                  ? ` · version ${app.update_ready} is ready`
                  : upToDate
                    ? " · up to date"
                    : !app.updates
                      ? " · development build, no updates"
                      : ""}
              </span>
              {app.update_ready ? (
                <button
                  className="primary small"
                  onClick={() => installUpdate().catch((err) => toast(String(err)))}
                >
                  Restart to update
                </button>
              ) : (
                app.updates && (
                  <button className="small" onClick={check} disabled={checking}>
                    {checking ? "Checking…" : "Check for updates"}
                  </button>
                )
              )}
            </div>
          </section>
        )}
      </div>
    </Modal>
  );
}
