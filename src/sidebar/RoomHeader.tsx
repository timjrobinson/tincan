import { useDialog } from "../ui/dialog-context";
import type { Room } from "../api/types";
import { setRoomMuted, useStore } from "../state";
import { useMenu } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { c } from "./classes";

/// The chatroom's name, which opens what can be done with the chatroom.
export function RoomHeader({ room }: { room: Room }) {
  const menu = useMenu();
  const openDialog = useDialog();
  const muted = useStore((s) => s.settings.muted_rooms.includes(room.id));
  return (
    <div className={c("room-menu")} ref={menu.root}>
      <button type="button" className={c("room-header")} aria-haspopup="menu" {...menu.trigger}>
        <span>{room.name}</span>
        {muted && <Icon name="bell-off" size={15} />}
        <Icon name="chevron" size={16} />
      </button>
      {menu.open && (
        <div className={c("menu")} role="menu" {...menu.list}>
          {room.status === "joined" && (
            <button
              type="button"
              role="menuitem"
              onClick={menu.pick(() => openDialog({ kind: "invite", room: room.id }))}
            >
              Invite people
            </button>
          )}
          {room.status === "joined" && (
            <button type="button" role="menuitem" onClick={menu.pick(() => void setRoomMuted(room.id, !muted))}>
              {muted ? "Show unread messages" : "Stop showing unread messages"}
            </button>
          )}
          {room.mine && (
            <>
              <button
                type="button"
                role="menuitem"
                onClick={menu.pick(() => openDialog({ kind: "channel", room: room.id, channelKind: "text" }))}
              >
                Add text channel
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={menu.pick(() => openDialog({ kind: "channel", room: room.id, channelKind: "voice" }))}
              >
                Add voice channel
              </button>
            </>
          )}
          {room.mine && !room.is_owner ? (
            <p className={c("menu-note")}>
              You made this chatroom on another of your devices. Its invite code is managed there,
              and deleting it is done there.
            </p>
          ) : (
            <button
              type="button"
              role="menuitem"
              className={c("danger")}
              onClick={menu.pick(() => openDialog({ kind: "leave", room: room.id }))}
            >
              {room.is_owner ? "Delete chatroom" : "Leave chatroom"}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
