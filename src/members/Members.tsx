import type { Member, Room } from "../api/types";
import { useStore } from "../state";
import { Avatar } from "../ui/Avatar";
import { compareNames } from "../ui/format";
import { Icon } from "../ui/Icon";
import { Who } from "../ui/Who";
import { MemberMenu } from "./MemberMenu";
import { Requests } from "./Requests";
import { c } from "./classes";

const DAY = 24 * 60 * 60 * 1000;

export function Members({ room, hidden }: { room: Room; hidden?: boolean }) {
  const me = useStore((s) => s.me.id);
  const ignored = useStore((s) => s.settings.ignored);
  const byName = (a: Member, b: Member) => compareNames(a.name, b.name);
  const active = room.members.filter((m) => m.active);
  const online = active.filter((m) => m.online).sort(byName);
  const offline = active.filter((m) => !m.online).sort(byName);
  // Two people under one name: the key picture is what tells them apart.
  const fold = (name: string) => name.trim().toLowerCase();
  const taken = new Map<string, number>();
  for (const m of active) taken.set(fold(m.name), (taken.get(fold(m.name)) ?? 0) + 1);
  // When they changed their name is by their clock; "recently" is by ours, read once a render.
  const now = Date.now();

  const row = (m: Member) => {
    const shared = (taken.get(fold(m.name)) ?? 0) > 1;
    const renamed = m.was && now - m.renamed_at < DAY ? m.was : null;
    const muted = ignored.includes(m.id);
    return (
      <li key={m.id} className={c(`${m.online ? "" : "offline"}${muted ? " ignored" : ""}`)}>
        <Who
          id={m.id}
          name={m.name}
          note={m.devices > 1 ? `${m.devices} devices` : undefined}
          className={c("member-who")}
        >
          <span className={c("presence")}>
            <Avatar id={m.id} name={m.name} size={30} />
            <i className={c(m.online ? "on" : "")} />
          </span>
          <span className={c("name")}>
            {m.name}
            {(renamed || muted) && <small>{muted ? "Ignored" : `was ${renamed}`}</small>}
          </span>
        </Who>
        {shared && (
          <span
            className={c("same-name")}
            data-tip="Someone else here uses this name. Their key pictures tell them apart."
          >
            <Icon name="alert" size={14} />
          </span>
        )}
        {m.is_owner && (
          <span className={c("owner")} data-tip="Owner">
            <Icon name="crown" size={14} />
          </span>
        )}
        {m.id !== me && <MemberMenu room={room} member={m} ignored={muted} />}
      </li>
    );
  };

  return (
    <aside className={c("members")} aria-label="Members" inert={hidden}>
      <Requests room={room} />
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
