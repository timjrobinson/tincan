import { useCallback } from "react";
import { useDialog, type Dialog } from "../ui/dialog-context";
import { AddDevice } from "./AddDevice";
import { AddRoom } from "./AddRoom";
import { Invite } from "./Invite";
import { Leave } from "./Leave";
import { NewChannel } from "./NewChannel";
import { RemoveMember } from "./RemoveMember";
import { Settings } from "./settings/Settings";

/// Shows the dialog that is open, if any. Each dialog reads what it needs from the store
/// itself: nothing here re-renders because something happened in a chatroom.
export function Dialogs({ dialog }: { dialog: Dialog | null }) {
  const open = useDialog();
  const close = useCallback(() => open(null), [open]);
  if (!dialog) return null;
  switch (dialog.kind) {
    case "add":
      return <AddRoom onClose={close} />;
    case "invite":
      return <Invite room={dialog.room} fresh={dialog.fresh} onClose={close} />;
    case "settings":
      return <Settings onClose={close} />;
    case "device":
      return <AddDevice onClose={close} />;
    case "channel":
      return <NewChannel room={dialog.room} kind={dialog.channelKind} onClose={close} />;
    case "leave":
      return <Leave room={dialog.room} onClose={close} />;
    case "remove":
      return <RemoveMember room={dialog.room} member={dialog.member} name={dialog.name} onClose={close} />;
  }
}
