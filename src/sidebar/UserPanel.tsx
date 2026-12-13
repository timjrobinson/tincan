import { useDialog } from "../ui/dialog-context";
import { copyText } from "../api/shell";
import { toast, useStore } from "../state";
import { Avatar } from "../ui/Avatar";
import { shortId } from "../ui/format";
import { Icon } from "../ui/Icon";
import { Who } from "../ui/Who";
import { c } from "./classes";

export function UserPanel() {
  const me = useStore((s) => s.me);
  const openDialog = useDialog();
  const name = me.name ?? "";
  return (
    <div className={c("user-panel")}>
      <Who id={me.id} name={name} note="This is you">
        <Avatar id={me.id} name={name} size={32} />
      </Who>
      <button
        type="button"
        className={c("who")}
        onClick={async () => {
          if (await copyText(me.id)) toast("Your ID was copied", "info");
          else toast("Your ID could not be copied");
        }}
        data-tip="Copy your ID"
      >
        <strong>{name}</strong>
        <span>{shortId(me.id)}</span>
      </button>
      <button
        type="button"
        className={c("ghost icon-btn")}
        onClick={() => openDialog({ kind: "settings" })}
        aria-label="Settings"
        data-tip="Settings"
      >
        <Icon name="gear" size={17} />
      </button>
    </div>
  );
}
