import { type Member, type Room } from "./api";
import { useDialog } from "./App";
import { run, useStore } from "./store";
import { Avatar, Icon, Who } from "./ui";

export function Members({ room }: { room: Room }) {
  const me = useStore((s) => s.me.id);
  const openDialog = useDialog();
  const byName = (a: Member, b: Member) =>
    a.name.localeCompare(b.name, undefined, { sensitivity: "base" });
  const active = room.members.filter((m) => m.active);
  const online = active.filter((m) => m.online).sort(byName);
  const offline = active.filter((m) => !m.online).sort(byName);

  const row = (m: Member) => (
    <li key={m.id} className={m.online ? "" : "offline"}>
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
        <span className="name">{m.name}</span>
      </Who>
      {m.is_owner && (
        <span className="owner" title="Owner">
          <Icon name="crown" size={14} />
        </span>
      )}
      {room.is_owner && m.id !== me && (
        <button
          className="ghost icon-btn small remove"
          onClick={() => openDialog({ kind: "remove", room: room.id, member: m.id, name: m.name })}
          aria-label={`Remove ${m.name}`}
          title={`Remove ${m.name}`}
        >
          <Icon name="x" size={14} />
        </button>
      )}
    </li>
  );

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
