import type { Room } from "../api/types";
import { Chat } from "../chat/Chat";
import { Members } from "../members/Members";
import { Sidebar } from "../sidebar/Sidebar";
import { setPane, useStore } from "../state";
import { useMedia } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { useDialog } from "../ui/dialog-context";
import { Rail } from "./Rail";
import { c } from "./classes";

/// The main screen: chatrooms, the open chatroom's channels, the conversation, members.
/// On a narrow screen the first two and the last are panels that slide in over the
/// conversation; while slid away they are out of reach of the keyboard too.
export function Shell() {
  const rooms = useStore((s) => s.rooms);
  const roomId = useStore((s) => s.roomId);
  const room = roomId ? rooms[roomId] : undefined;
  const pane = useStore((s) => s.pane);
  const navSlides = useMedia("(max-width: 700px)");
  const membersSlide = useMedia("(max-width: 860px)");
  const joined = room?.status === "joined";

  return (
    <div className={c(`shell${joined ? "" : " no-members"}${pane ? ` show-${pane}` : ""}`)}>
      {pane && <div className={c("pane-scrim")} onClick={() => setPane(null)} />}
      {!joined && (
        <button
          type="button"
          className={c("ghost icon-btn only-narrow floating")}
          onClick={() => setPane("nav")}
          aria-label="Chatrooms"
        >
          <Icon name="menu" size={20} />
        </button>
      )}
      <Rail rooms={rooms} current={roomId} hidden={navSlides && pane !== "nav"} />
      <Sidebar room={room} hidden={navSlides && pane !== "nav"} />
      {room ? joined ? <Chat room={room} /> : <Waiting room={room} /> : <Empty />}
      {room && joined && <Members room={room} hidden={membersSlide && pane !== "members"} />}
    </div>
  );
}

function Empty() {
  const openDialog = useDialog();
  return (
    <main className={c("center")}>
      <div className={c("mark")}>
        <Icon name="lock" size={26} />
      </div>
      <h1>No chatrooms yet</h1>
      <p>Create one and send the invite code to your friends, or paste a code someone sent you.</p>
      <button type="button" className={c("primary")} onClick={() => openDialog({ kind: "add" })}>
        Add a chatroom
      </button>
    </main>
  );
}

/// A chatroom we are not in: asked and waiting, turned away, or removed.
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
    <main className={c("center")}>
      <div className={c("mark")}>
        <Icon name={room.status === "pending" ? "clock" : "lock"} size={26} />
      </div>
      <h1>{text[0]}</h1>
      <p>{text[1]}</p>
      <button type="button" onClick={() => openDialog({ kind: "leave", room: room.id })}>
        {room.status === "pending" ? "Cancel request" : "Remove from list"}
      </button>
    </main>
  );
}
