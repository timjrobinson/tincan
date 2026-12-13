import type { Room } from "../api/types";
import { roomUnread, selectRoom, useStore } from "../state";
import { compareNames, hueOf, initials } from "../ui/format";
import { Icon } from "../ui/Icon";
import { useDialog } from "../ui/dialog-context";
import { c } from "./classes";

/// The chatrooms, down the left.
export function Rail({ rooms, current, hidden }: { rooms: Record<string, Room>; current: string | null; hidden?: boolean }) {
  const openDialog = useDialog();
  const list = Object.values(rooms).sort((a, b) => compareNames(a.name, b.name));
  return (
    <nav className={c("rail")} aria-label="Chatrooms" inert={hidden}>
      {list.map((r) => (
        <RailButton key={r.id} room={r} active={r.id === current} />
      ))}
      <button
        type="button"
        className={c("rail-btn add")}
        onClick={() => openDialog({ kind: "add" })}
        data-tip="Add a chatroom"
        aria-label="Add a chatroom"
      >
        <Icon name="plus" size={22} />
      </button>
    </nav>
  );
}

function RailButton({ room, active }: { room: Room; active: boolean }) {
  const unread = useStore((s) => roomUnread(s, room));
  const requests = room.join_requests.length;
  const waiting = room.status !== "joined";
  return (
    <button
      type="button"
      className={c(`rail-btn${active ? " active" : ""}${waiting ? " waiting" : ""}`)}
      style={{ "--hue": hueOf(room.id) } as React.CSSProperties}
      onClick={() => selectRoom(room.id)}
      data-tip={room.name}
      aria-label={room.name}
      aria-current={active}
    >
      {waiting ? <Icon name="clock" size={20} /> : initials(room.name)}
      {requests > 0 ? (
        <span className={c("badge")} aria-label={`${requests} join requests`}>
          {requests}
        </span>
      ) : (
        unread && !active && <span className={c("dot")} aria-label="Unread messages" />
      )}
    </button>
  );
}
