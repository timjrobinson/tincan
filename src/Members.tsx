import { useRef, useState } from "react";
import { inTauri, type Member, type Room } from "./api";
import { useDialog } from "./App";
import { run, setVolume, toggleIgnored, useStore, watchStream } from "./store";
import { Avatar, Icon, useDismiss, Who } from "./ui";

const DAY = 24 * 60 * 60 * 1000;

export function Members({ room }: { room: Room }) {
  const me = useStore((s) => s.me.id);
  const ignored = useStore((s) => s.settings.ignored);
  const byName = (a: Member, b: Member) =>
    a.name.localeCompare(b.name, undefined, { sensitivity: "base" });
  const active = room.members.filter((m) => m.active);
  const online = active.filter((m) => m.online).sort(byName);
  const offline = active.filter((m) => !m.online).sort(byName);
  // Two people under one name: the key picture is what tells them apart.
  const fold = (name: string) => name.trim().toLowerCase();
  const taken = new Map<string, number>();
  for (const m of active) taken.set(fold(m.name), (taken.get(fold(m.name)) ?? 0) + 1);

  const row = (m: Member) => {
    const shared = (taken.get(fold(m.name)) ?? 0) > 1;
    const renamed = m.was && Date.now() - m.renamed_at < DAY ? m.was : null;
    const muted = ignored.includes(m.id);
    return (
      <li key={m.id} className={`${m.online ? "" : "offline"}${muted ? " ignored" : ""}`}>
        <Who
          id={m.id}
          name={m.name}
          note={m.devices > 1 ? `${m.devices} devices` : undefined}
          className="member-who"
        >
          <span className="presence">
            <Avatar id={m.id} name={m.name} size={30} />
            <i className={m.online ? "on" : ""} />
          </span>
          <span className="name">
            {m.name}
            {(renamed || muted) && (
              <small>{muted ? "Ignored" : `was ${renamed}`}</small>
            )}
          </span>
        </Who>
        {shared && (
          <span
            className="same-name"
            data-tip="Someone else here uses this name. Their key pictures tell them apart."
          >
            <Icon name="alert" size={14} />
          </span>
        )}
        {m.is_owner && (
          <span className="owner" data-tip="Owner">
            <Icon name="crown" size={14} />
          </span>
        )}
        {m.id !== me && <MemberMenu room={room} member={m} ignored={muted} />}
      </li>
    );
  };

  return (
    <aside className="members" aria-label="Members">
      {room.join_requests.length > 0 && (
        <section className="requests">
          <h3>Wants to join — {room.join_requests.length}</h3>
          {room.join_requests.map((r) => (
            <div key={r.id} className="request">
              <Who id={r.person} name={r.name} className="request-who">
                <Avatar id={r.person} name={r.name} size={30} />
                <span className="name">{r.name}</span>
              </Who>
              <div className="request-actions">
                <button
                  className="primary small"
                  onClick={() => run("approve_join", { room: room.id, requester: r.id })}
                >
                  Approve
                </button>
                <button
                  className="small"
                  data-tip="They will not be able to ask again"
                  onClick={() => run("deny_join", { room: room.id, requester: r.id })}
                >
                  Decline
                </button>
              </div>
            </div>
          ))}
        </section>
      )}
      <h3>Online — {online.length}</h3>
      <ul>{online.map(row)}</ul>
      {offline.length > 0 && (
        <>
          <h3>Offline — {offline.length}</h3>
          <ul>{offline.map(row)}</ul>
        </>
      )}
    </aside>
  );
}

/// How loud one person is in voice, on this device only.
export function Volume({ person }: { person: string }) {
  const saved = useStore((s) => s.settings.volumes[person] ?? 100);
  const [volume, setLocal] = useState(saved);
  return (
    <label className="volume">
      <span>
        Voice volume <output>{volume}%</output>
      </span>
      <input
        type="range"
        min={0}
        max={200}
        step={10}
        value={volume}
        onChange={(e) => {
          const next = Number(e.target.value);
          setLocal(next);
          void setVolume(person, next);
        }}
      />
      {volume !== 100 && (
        <button
          type="button"
          className="small"
          onClick={() => {
            setLocal(100);
            void setVolume(person, 100);
          }}
        >
          Back to normal
        </button>
      )}
    </label>
  );
}

/// What one person can do about another without the owner: stop hearing from them, or turn
/// them up or down in voice. The owner can also remove them.
function MemberMenu({ room, member, ignored }: { room: Room; member: Member; ignored: boolean }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const openDialog = useDialog();
  // What they are showing of their screen, if it is to the voice channel we are in.
  const voice = useStore((s) => s.voice);
  const watching = useStore((s) => s.watching?.device);
  const stream = inTauri
    ? room.voice.find(
        (v) =>
          v.member === member.id && v.stream !== null && voice?.room === room.id && voice.channel === v.channel,
      )
    : undefined;
  useDismiss(open, ref, () => setOpen(false));
  return (
    <div className="member-menu" ref={ref}>
      <button
        className="ghost icon-btn small more"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        aria-label={`Options for ${member.name}`}
        data-tip="Options"
      >
        <Icon name="more" size={16} />
      </button>
      {open && (
        <div className="menu" role="menu">
          {stream && stream.id !== watching && (
            <button
              role="menuitem"
              onClick={() => {
                setOpen(false);
                watchStream(room.id, stream.id);
              }}
            >
              Watch stream
            </button>
          )}
          <button
            role="menuitem"
            onClick={() => {
              setOpen(false);
              void toggleIgnored(member.id);
            }}
          >
            {ignored ? "Stop ignoring" : "Ignore"}
          </button>
          <p className="menu-note">
            {ignored
              ? "Nothing of theirs reaches this device."
              : "Hides their messages and pictures and silences them in voice, on this device only."}
          </p>
          {inTauri && !ignored && <Volume person={member.id} />}
          {room.mine && (
            <button
              role="menuitem"
              className="danger"
              onClick={() => {
                setOpen(false);
                openDialog({ kind: "remove", room: room.id, member: member.id, name: member.name });
              }}
            >
              Remove from chatroom
            </button>
          )}
        </div>
      )}
    </div>
  );
}
