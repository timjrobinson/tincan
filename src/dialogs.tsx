import qrcode from "qrcode-generator";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import {
  audioDevices,
  checkUpdate,
  copyText,
  installUpdate,
  inTauri,
  invoke,
  type AudioDevice,
  type Room,
} from "./api";
import { useDialog, type Dialog } from "./App";
import {
  run,
  selectRoom,
  setTheme,
  toast,
  toggleIgnored,
  updateSettings,
  useStore,
  type Theme,
} from "./store";
import { Icon, Modal, Picker, shortId } from "./ui";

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
      return <RemoveMember room={dialog.room} member={dialog.member} name={dialog.name} onClose={close} />;
  }
}

function RemoveMember({
  room,
  member,
  name,
  onClose,
}: {
  room: string;
  member: string;
  name: string;
  onClose: () => void;
}) {
  const [purge, setPurge] = useState(false);
  return (
    <Modal title={`Remove ${name}?`} onClose={onClose}>
      <p>
        They will be disconnected, on every device they use, and stop receiving new messages. What
        they already have stays with them. They can ask to join again.
      </p>
      <label className="check">
        <input type="checkbox" checked={purge} onChange={(e) => setPurge(e.target.checked)} />
        <span>
          Also delete everything they wrote here
          <small>Their messages and pictures are removed for every member. This cannot be undone.</small>
        </span>
      </label>
      <div className="actions">
        <button onClick={onClose}>Cancel</button>
        <button
          className="danger-fill"
          onClick={async () => {
            await run("remove_member", { room, member, purge });
            onClose();
          }}
        >
          {purge ? "Remove and delete" : "Remove"}
        </button>
      </div>
    </Modal>
  );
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

/// An invite code: a chatroom's ID, or that plus the part its owner can replace.
const INVITE_CODE = /^([0-9a-f]{64}|[0-9a-f]{80})$/i;

/// First the question, create or join, and only then the one thing that answer needs. With
/// both on one screen people pasted invite codes in as the name of a new chatroom.
function AddRoom({ onClose }: { onClose: () => void }) {
  const open = useDialog();
  const [step, setStep] = useState<"choose" | "create" | "join">("choose");
  const [name, setName] = useState("");
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);

  const join = async (invite: string) => {
    const room = await run<Room>("join_room", { code: invite });
    if (room) {
      selectRoom(room.id);
      onClose();
    }
    return room;
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    const pasted = name.replace(/\s+/g, "");
    if (step === "join") {
      await join(code.replace(/\s+/g, ""));
    } else if (INVITE_CODE.test(pasted)) {
      // Nobody names a chatroom like this: it is a code someone sent them.
      if (await join(pasted)) toast("That was an invite code, so you have asked to join it", "info");
    } else {
      const room = await run<Room>("create_room", { name });
      if (room) {
        selectRoom(room.id);
        open({ kind: "invite", room: room.id, fresh: true });
      }
    }
    setBusy(false);
  };

  if (step === "choose") {
    return (
      <Modal title="Add a chatroom" onClose={onClose}>
        <div className="choices">
          <button className="choice" onClick={() => setStep("join")} autoFocus>
            <Icon name="people" size={24} />
            <strong>Join a chatroom</strong>
            <span>A friend sent me an invite code</span>
          </button>
          <button className="choice" onClick={() => setStep("create")}>
            <Icon name="plus" size={24} />
            <strong>Create a chatroom</strong>
            <span>Start a new one and invite my friends</span>
          </button>
        </div>
      </Modal>
    );
  }

  return (
    <Modal title={step === "create" ? "Create a chatroom" : "Join a chatroom"} onClose={onClose}>
      <form onSubmit={submit}>
        {step === "create" ? (
          <>
            <p>
              You get an invite code to give to your friends, and you approve everyone who asks
              to join.
            </p>
            <label>
              Chatroom name
              {/* No maxLength: a pasted invite code has to arrive whole to be recognised. */}
              <input
                key="name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="The group chat"
                autoFocus
              />
            </label>
          </>
        ) : (
          <>
            <p>Paste the invite code your friend sent you. They will be asked to let you in.</p>
            <label>
              Invite code
              <input
                key="code"
                className="mono"
                value={code}
                onChange={(e) => setCode(e.target.value)}
                placeholder="The code your friend sent"
                spellCheck={false}
                autoFocus
              />
            </label>
          </>
        )}
        <div className="actions">
          <button type="button" onClick={() => setStep("choose")}>
            Back
          </button>
          <button className="primary" disabled={busy || !(step === "create" ? name : code).trim()}>
            {step === "create" ? "Create chatroom" : "Ask to join"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function Invite({ room, fresh, onClose }: { room: Room; fresh?: boolean; onClose: () => void }) {
  const [copied, setCopied] = useState(false);
  const [resetting, setResetting] = useState(false);
  return (
    <Modal title={fresh ? `${room.name} is ready` : `Invite people to ${room.name}`} onClose={onClose}>
      <p>
        Send this code to the people you want here. When they paste it into Tincan,{" "}
        {room.is_owner ? "you get" : "the owner gets"} a request to approve. The code alone does not
        let anyone in.
      </p>
      <div className="code">
        <code>{room.invite}</code>
        <button
          className="primary"
          onClick={async () => {
            await copyText(room.invite);
            setCopied(true);
            setTimeout(() => setCopied(false), 2000);
          }}
        >
          <Icon name={copied ? "check" : "copy"} size={16} />
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      {room.is_owner ? (
        <>
          <p className="note">
            People can only ask to join while Tincan is running on this device, because the
            chatroom's address lives here.
          </p>
          {/* A chatroom made a moment ago has nothing to pause or replace yet. */}
          {!fresh && (
            <>
              <label className="check">
                <input
                  type="checkbox"
                  checked={room.accepting}
                  onChange={(e) => run("set_accepting", { room: room.id, accepting: e.target.checked })}
                />
                <span>
                  Take requests to join
                  <small>
                    Switch this off and nobody new can ask. Your own and other members' new devices
                    still get in.
                  </small>
                </span>
              </label>
              <div className="row">
                <span>
                  {resetting
                    ? "The code above stops working, for everyone who has it."
                    : "If the code has got to people it should not have, replace it."}
                </span>
                {resetting ? (
                  <span className="pair">
                    <button className="small" onClick={() => setResetting(false)}>
                      Keep it
                    </button>
                    <button
                      className="small danger-fill"
                      onClick={async () => {
                        await run("reset_invite", { room: room.id });
                        setResetting(false);
                      }}
                    >
                      Replace
                    </button>
                  </span>
                ) : (
                  <button className="small" onClick={() => setResetting(true)}>
                    New code
                  </button>
                )}
              </div>
              {room.declined > 0 && (
                <div className="row">
                  <span>
                    {room.declined === 1
                      ? "One declined device or person is turned away without asking you."
                      : `${room.declined} declined devices and people are turned away without asking you.`}
                  </span>
                  <button className="small" onClick={() => run("forget_declined", { room: room.id })}>
                    Let them ask again
                  </button>
                </div>
              )}
            </>
          )}
        </>
      ) : (
        <p className="note">If this code has stopped working, ask the owner for the current one.</p>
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

const KB = 1024;
const MB = 1024 * KB;
const AUTO_IMAGES: [number, string][] = [
  [8 * MB, "All of them"],
  [MB, "Up to 1 MB"],
  [256 * KB, "Up to 256 KB"],
  [0, "None"],
];
const STORAGE: [number, string][] = [
  [500, "500 MB"],
  [2048, "2 GB"],
  [10240, "10 GB"],
];

/// How this computer shows its screen. Only where it can.
function ScreenSettings() {
  const settings = useStore((s) => s.settings);
  const supported = useStore((s) => s.screens.supported);
  if (!supported) return null;
  return (
    <section>
      <h3>Showing your screen</h3>
      <div className="row">
        <span>Picture size</span>
        <Picker
          label="Picture size"
          value={settings.stream_height}
          options={[
            [0, "Automatic"],
            [720, "Up to 720p"],
            [1080, "Up to 1080p"],
            [1440, "Up to 1440p"],
            [2160, "Up to 4K"],
          ]}
          onChange={(stream_height) => updateSettings({ stream_height })}
        />
      </div>
      <div className="row">
        <span>Frames a second</span>
        <Picker
          label="Frames a second"
          value={settings.stream_fps}
          options={[
            [30, "30"],
            [60, "60"],
          ]}
          onChange={(stream_fps) => updateSettings({ stream_fps })}
        />
      </div>
      <p className="note">
        Your screen is sent at its own size unless it is larger than this. Automatic is up to
        4K where the graphics card does the encoding (NVIDIA, for now), which takes little of
        your processor at any size, and up to 1440p otherwise, where a larger picture and
        more frames take more of it while you play. Either way it takes your connection:
        about 6 Mbit/s for 1080p at 60, 9 for 1440p, 17 for 4K, to each person watching.
        Nothing is sent while nobody watches. Changes apply the next time you start.
      </p>
    </section>
  );
}

/// What voice is played on and which microphone it uses. Asked of the system each time
/// Settings opens, so a headset plugged in since then is there.
function SoundSettings() {
  const settings = useStore((s) => s.settings);
  const [found, setFound] = useState<{ inputs: AudioDevice[]; outputs: AudioDevice[] } | null>(null);
  useEffect(() => {
    let live = true;
    audioDevices()
      .then((list) => live && setFound(list))
      .catch(() => live && setFound({ inputs: [], outputs: [] }));
    return () => {
      live = false;
    };
  }, []);
  const options = (devices: AudioDevice[], chosen: string): [string, string][] => [
    ["", "System default"],
    ...devices.map((d): [string, string] => [d.id, d.name]),
    // Unplugged, perhaps. It is kept, and used again when it is back.
    ...(chosen && !devices.some((d) => d.id === chosen)
      ? [[chosen, "Not connected (using the default)"] as [string, string]]
      : []),
  ];
  return (
    <section>
      <h3>Sound</h3>
      <div className="row">
        <span>Play voice on</span>
        <Picker
          label="Play voice on"
          value={settings.audio_out}
          options={options(found?.outputs ?? [], found ? settings.audio_out : "")}
          disabled={!found}
          onChange={(audio_out) => updateSettings({ audio_out })}
        />
      </div>
      <div className="row">
        <span>Microphone</span>
        <Picker
          label="Microphone"
          value={settings.audio_in}
          options={options(found?.inputs ?? [], found ? settings.audio_in : "")}
          disabled={!found}
          onChange={(audio_in) => updateSettings({ audio_in })}
        />
      </div>
      <p className="note">
        Only Tincan's voice goes here. Games and everything else stay where the system sends
        them. To set how loud one person is, use the sliders button beside their name in a voice
        channel.
      </p>
    </section>
  );
}

function DataSettings() {
  const settings = useStore((s) => s.settings);
  const rooms = useStore((s) => s.rooms);
  const nameOf = (id: string) => {
    for (const room of Object.values(rooms)) {
      const member = room.members.find((m) => m.id === id);
      if (member) return member.name;
    }
    return shortId(id);
  };
  return (
    <>
      <section>
        <h3>Data</h3>
        <label className="check">
          <input
            type="checkbox"
            checked={settings.data_saver}
            onChange={(e) => updateSettings({ data_saver: e.target.checked })}
          />
          <span>
            Data saver
            <small>
              For mobile data or a slow connection. Only the chatroom you are looking at stays
              connected, with a few connections rather than one to everybody; the others check in
              every quarter of an hour. Pictures over 256 KB wait until you tap them.
            </small>
          </span>
        </label>
        <div className="row">
          <span>Download pictures by themselves</span>
          <Picker
            label="Download pictures by themselves"
            value={settings.data_saver ? Math.min(settings.auto_image_bytes, 256 * KB) : settings.auto_image_bytes}
            options={AUTO_IMAGES}
            disabled={settings.data_saver && settings.auto_image_bytes > 256 * KB}
            onChange={(auto_image_bytes) => updateSettings({ auto_image_bytes })}
          />
        </div>
        <div className="row">
          <span>Space for pictures, oldest cleared first</span>
          <Picker
            label="Space for pictures"
            value={settings.image_cache_mb}
            options={STORAGE}
            onChange={(image_cache_mb) => updateSettings({ image_cache_mb })}
          />
        </div>
      </section>
      {settings.ignored.length > 0 && (
        <section>
          <h3>Ignored people</h3>
          {settings.ignored.map((id) => (
            <div className="row" key={id}>
              <span>{nameOf(id)}</span>
              <button className="small" onClick={() => toggleIgnored(id)}>
                Stop ignoring
              </button>
            </div>
          ))}
        </section>
      )}
    </>
  );
}

function Security() {
  const [has, setHas] = useState<boolean | null>(null);
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    void invoke<{ password: boolean }>("get_security").then((s) => setHas(s.password));
  }, []);
  if (has === null) return null;

  const change = async (password: string | null) => {
    setBusy(true);
    try {
      await invoke("set_password", { current: has ? current : null, new: password });
      setHas(password !== null);
      setOpen(false);
      setCurrent("");
      setNext("");
      setAgain("");
      toast(password === null ? "Password removed" : "Password set", "info");
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err));
    }
    setBusy(false);
  };
  const ready = next !== "" && next === again && (!has || current !== "");

  return (
    <section>
      <h3>Security</h3>
      <div className="row">
        <span>
          {has
            ? "Tincan asks for your password when it starts"
            : "Ask for a password or passcode when Tincan starts"}
        </span>
        <button className="small" onClick={() => setOpen(!open)}>
          {open ? "Cancel" : has ? "Change" : "Set a password"}
        </button>
      </div>
      {open && (
        <form
          className="security"
          onSubmit={(e) => {
            e.preventDefault();
            if (ready) void change(next);
          }}
        >
          {has && (
            <input
              type="password"
              value={current}
              onChange={(e) => setCurrent(e.target.value)}
              placeholder="Current password"
              aria-label="Current password"
              autoComplete="current-password"
            />
          )}
          <input
            type="password"
            value={next}
            onChange={(e) => setNext(e.target.value)}
            placeholder={has ? "New password" : "Password or passcode"}
            aria-label="New password"
            autoComplete="new-password"
          />
          <input
            type="password"
            value={again}
            onChange={(e) => setAgain(e.target.value)}
            placeholder="The same again"
            aria-label="New password again"
            autoComplete="new-password"
          />
          <p className="menu-note">
            This device's keys are stored encrypted with it; your message history is not. It
            cannot be recovered: forget it and your profile on this device is gone. The longer
            it is, the harder it is to guess for someone who has a copy of your data.
          </p>
          <div className="row">
            {has ? (
              <button
                type="button"
                className="small danger"
                disabled={busy || current === ""}
                onClick={() => void change(null)}
              >
                Remove password
              </button>
            ) : (
              <span />
            )}
            <button className="primary" disabled={busy || !ready}>
              {busy ? "Saving…" : has ? "Change password" : "Set password"}
            </button>
          </div>
        </form>
      )}
    </section>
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
        <Security />
        {inTauri && <SoundSettings />}
        <ScreenSettings />
        <DataSettings />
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
