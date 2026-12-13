import { invoke } from "../api/core";
import { useStore } from "../state";
import { useAction } from "../ui/hooks";
import { FormError, Modal } from "../ui/Modal";
import { c } from "./classes";

/// Deleting a chatroom of ours, leaving someone else's, or dropping one we never got into.
export function Leave({ room: id, onClose }: { room: string; onClose: () => void }) {
  const room = useStore((s) => s.rooms[id]);
  const linked = useStore((s) => s.me.devices > 1);
  const { busy, error, go } = useAction();
  // Gone already: by this very dialog, or from another device.
  if (!room) return null;
  const where = linked ? "all your devices" : "this device";
  const [title, text, action] = room.is_owner
    ? [
        `Delete ${room.name}?`,
        `This removes the chatroom and its history from ${where} and closes the invite code, so nobody new can join. Members keep their own copies and can still talk to each other.`,
        "Delete chatroom",
      ]
    : room.status === "joined"
      ? [
          `Leave ${room.name}?`,
          `This removes the chatroom and its history from ${where}. The others keep what you wrote, and you stay on its member list until the owner removes you. You can come back with an invite code.`,
          "Leave chatroom",
        ]
      : ["Remove from your list?", "You can ask to join again later with the invite code.", "Remove"];
  return (
    <Modal title={title} onClose={onClose}>
      <p>{text}</p>
      <FormError error={error} />
      <div className={c("actions")}>
        <button type="button" onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className={c("danger-fill")}
          disabled={busy}
          onClick={async () => {
            if (await go(() => invoke("leave_room", { room: id }))) onClose();
          }}
        >
          {action}
        </button>
      </div>
    </Modal>
  );
}
