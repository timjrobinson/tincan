import { useState } from "react";
import { invoke } from "../api/core";
import type { ChannelKind } from "../api/types";
import { clip, MAX_NAME_LEN } from "../limits";
import { useAction } from "../ui/hooks";
import { FormError, Modal } from "../ui/Modal";
import { c } from "./classes";

export function NewChannel({ room, kind, onClose }: { room: string; kind: ChannelKind; onClose: () => void }) {
  const [name, setName] = useState("");
  const { busy, error, go } = useAction();
  return (
    <Modal title={`New ${kind} channel`} onClose={onClose}>
      <form
        onSubmit={async (e) => {
          e.preventDefault();
          if (await go(() => invoke("create_channel", { room, kind, name }))) onClose();
        }}
      >
        <label>
          Channel name
          <input
            value={name}
            onChange={(e) => setName(clip(e.target.value, MAX_NAME_LEN))}
            placeholder={kind === "text" ? "memes" : "Gaming"}
            autoFocus
          />
        </label>
        <FormError error={error} />
        <div className={c("actions")}>
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button className={c("primary")} disabled={busy || !name.trim()}>
            Create channel
          </button>
        </div>
      </form>
    </Modal>
  );
}
