import { useDialog } from "../ui/dialog-context";
import { inTauri } from "../api/core";
import type { Member, Room } from "../api/types";
import { setIgnored, useStore, watchStream } from "../state";
import { useMenu } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { Volume } from "../ui/Volume";
import { c } from "./classes";

/// What one person can do about another without the owner: stop hearing from them, or turn
/// them up or down in voice. The owner can also remove them.
export function MemberMenu({ room, member, ignored }: { room: Room; member: Member; ignored: boolean }) {
  const menu = useMenu();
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
  return (
    <div className={c("member-menu")} ref={menu.root}>
      <button
        type="button"
        className={c("ghost icon-btn small more")}
        aria-haspopup="menu"
        aria-label={`Options for ${member.name}`}
        data-tip="Options"
        {...menu.trigger}
      >
        <Icon name="more" size={16} />
      </button>
      {menu.open && (
        <div className={c("menu")} role="menu" {...menu.list}>
          {stream && stream.id !== watching && (
            <button type="button" role="menuitem" onClick={menu.pick(() => watchStream(room.id, stream.id))}>
              Watch stream
            </button>
          )}
          <button type="button" role="menuitem" onClick={menu.pick(() => void setIgnored(member.id, !ignored))}>
            {ignored ? "Stop ignoring" : "Ignore"}
          </button>
          <p className={c("menu-note")}>
            {ignored
              ? "Nothing of theirs reaches this device."
              : "Hides their messages and pictures and silences them in voice, on this device only."}
          </p>
          {inTauri && !ignored && <Volume person={member.id} />}
          {room.mine && (
            <button
              type="button"
              role="menuitem"
              className={c("danger")}
              onClick={menu.pick(() =>
                openDialog({ kind: "remove", room: room.id, member: member.id, name: member.name }),
              )}
            >
              Remove from chatroom
            </button>
          )}
        </div>
      )}
    </div>
  );
}
