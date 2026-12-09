import qrcode from "qrcode-generator";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { checkUpdate, copyText, installUpdate, invoke, type Room } from "./api";
import { useDialog, type Dialog } from "./App";
import { run, selectRoom, setTheme, toast, useStore, type Theme } from "./store";
import { Icon, Modal } from "./ui";

export function Dialogs({ dialog }: { dialog: Dialog | null }) {
  const open = useDialog();
  const rooms = useStore((s) => s.rooms);
  const linked = useStore((s) => s.me.devices > 1);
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
    case "device":
      return <AddDevice onClose={close} />;
    case "channel":
      return <NewChannel room={dialog.room} kind={dialog.channelKind} onClose={close} />;
    case "leave": {
      const room = rooms[dialog.room];
      if (!room) return null;
      const joined = room.status === "joined";
      const [title, text, action] = room.is_owner
        ? [
            `Delete ${room.name}?`,
            `This removes the chatroom and its history from ${
              linked ? "all your devices" : "this device"
            } and closes the invite code, so nobody new can join. Members keep their own copies and can still talk to each other.`,
            "Delete chatroom",
          ]
        : joined
          ? [
              `Leave ${room.name}?`,
              `This removes the chatroom and its history from ${
                linked ? "all your devices" : "this device"
              }. To come back you will need to ask to join again.`,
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
          They will be disconnected, on every device they use, and stop receiving new messages.
          What they already have stays with them. They can ask to join again.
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
          People can only ask to join while Tincan is running on this device, because the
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

/// Where a new device types the code another one is showing.
export function LinkForm() {
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  return (
    <form
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        // On success the profile arrives and this screen goes away by itself.
        await run("link_join", { code: code.replace(/\s+/g, "") });
        setBusy(false);
      }}
    >
      <label>
        Device code
        <input
          className="mono"
          value={code}
          onChange={(e) => setCode(e.target.value)}
          placeholder="Paste the code from your other device"
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          autoFocus
        />
      </label>
      <div className="actions">
        <button className="primary" disabled={busy || !code.trim()}>
          {busy ? "Linking…" : "Link this device"}
        </button>
      </div>
    </form>
  );
}

function QrCode({ text }: { text: string }) {
  const path = useMemo(() => {
    // Capitals and digits only pack much tighter into a QR code.
    const qr = qrcode(0, "M");
    qr.addData(text.toUpperCase(), "Alphanumeric");
    qr.make();
    const n = qr.getModuleCount();
    let d = "";
    for (let r = 0; r < n; r++) {
      for (let c = 0; c < n; c++) if (qr.isDark(r, c)) d += `M${c + 2} ${r + 2}h1v1h-1z`;
    }
    return { d, size: n + 4 };
  }, [text]);
  return (
    <svg className="qr" viewBox={`0 0 ${path.size} ${path.size}`} role="img" aria-label="Device code as a QR code">
      <rect width={path.size} height={path.size} fill="#fff" />
      <path d={path.d} fill="#000" />
    </svg>
  );
}

/// Shows a one-time code that makes another phone or computer a device of this person.
function AddDevice({ onClose }: { onClose: () => void }) {
  const devices = useStore((s) => s.me.devices);
  const [before] = useState(devices);
  const [code, setCode] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    let current = true;
    invoke<{ code: string }>("link_start").then(
      (r) => current && setCode(r.code),
      (err) => {
        toast(err instanceof Error ? err.message : String(err));
        onClose();
      },
    );
    return () => {
      current = false;
      void invoke("link_cancel").catch(() => {});
    };
  }, []);
  if (devices > before) {
    return (
      <Modal title="Device added" onClose={onClose}>
        <p>
          That device is now you as well. It is joining your chatrooms: straight away for the ones
          you own here, and for the others as soon as their owner is online.
        </p>
        <div className="actions">
          <button className="primary" onClick={onClose}>
            Done
          </button>
        </div>
      </Modal>
    );
  }
  return (
    <Modal title="Add a device" onClose={onClose}>
      <p>
        Install Tincan on your other phone or computer, choose{" "}
        <em>I already use Tincan on another device</em> on its first screen, and give it this code.
      </p>
      {code ? (
        <>
          <QrCode text={code} />
          <div className="code">
            <code>{code}</code>
            <button
              className="primary"
              onClick={async () => {
                await copyText(code);
                setCopied(true);
                setTimeout(() => setCopied(false), 2000);
              }}
            >
              <Icon name={copied ? "check" : "copy"} size={16} />
              {copied ? "Copied" : "Copy"}
            </button>
          </div>
        </>
      ) : (
        <div className="loading">Making a code…</div>
      )}
      <p className="note">
        The code works once, for ten minutes, while this window is open. Treat it like a password:
        whoever uses it becomes you in every chatroom. Keep it off anything public.
      </p>
      <div className="actions">
        <button onClick={onClose}>Cancel</button>
      </div>
    </Modal>
  );
}

function Settings({ onClose }: { onClose: () => void }) {
  const open = useDialog();
  const devices = useStore((s) => s.me.devices);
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
          <h3>Your devices</h3>
          <div className="row">
            <span>
              {devices > 1
                ? `${devices} devices share this profile`
                : "Use Tincan as the same person on your phone or another computer"}
            </span>
            <button className="small" onClick={() => open({ kind: "device" })}>
              Add a device
            </button>
          </div>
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
