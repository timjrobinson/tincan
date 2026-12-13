import { useState } from "react";
import { invoke } from "../api/core";
import { useAction } from "../ui/hooks";
import { FormError, Modal } from "../ui/Modal";
import { c } from "./classes";

export function RemoveMember({
  room,
  member,
  name,
  onClose,
}: {
  room: string;
  member: string;
  name: string;
  onClose: () => void;
}) {
  const [purge, setPurge] = useState(false);
  const { busy, error, go } = useAction();
  return (
    <Modal title={`Remove ${name}?`} onClose={onClose}>
      <p>
        They will be disconnected, on every device they use, and stop receiving new messages. What
        they already have stays with them. They can ask to join again.
      </p>
      <label className={c("check")}>
        <input type="checkbox" checked={purge} onChange={(e) => setPurge(e.target.checked)} />
        <span>
          Also delete everything they wrote here
          <small>Their messages and pictures are removed for every member. This cannot be undone.</small>
        </span>
      </label>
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
            if (await go(() => invoke("remove_member", { room, member, purge }))) onClose();
          }}
        >
          {purge ? "Remove and delete" : "Remove"}
        </button>
      </div>
    </Modal>
  );
}
