import { useState } from "react";
import { useDialog } from "../ui/dialog-context";
import { invoke } from "../api/core";
import type { Room } from "../api/types";
import { selectRoom, toast } from "../state";
import { useAction } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { FormError, Modal } from "../ui/Modal";
import { c } from "./classes";

/// An invite code: a chatroom's ID, or that plus the part its owner can replace.
const INVITE_CODE = /^([0-9a-f]{64}|[0-9a-f]{80})$/i;

/// First the question, create or join, and only then the one thing that answer needs. With
/// both on one screen people pasted invite codes in as the name of a new chatroom.
export function AddRoom({ onClose }: { onClose: () => void }) {
  const open = useDialog();
  const [step, setStep] = useState<"choose" | "create" | "join">("choose");
  const [name, setName] = useState("");
  const [code, setCode] = useState("");
  const { busy, error, go } = useAction();

  const join = async (invite: string) => {
    const room = await invoke<Room>("join_room", { code: invite });
    selectRoom(room.id);
    onClose();
  };

  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    void go(async () => {
      const pasted = name.replace(/\s+/g, "");
      if (step === "join") {
        await join(code.replace(/\s+/g, ""));
      } else if (INVITE_CODE.test(pasted)) {
        // Nobody names a chatroom like this: it is a code someone sent them.
        await join(pasted);
        toast("That was an invite code, so you have asked to join it", "info");
      } else {
        const room = await invoke<Room>("create_room", { name });
        selectRoom(room.id);
        open({ kind: "invite", room: room.id, fresh: true });
      }
    });
  };

  if (step === "choose") {
    return (
      <Modal title="Add a chatroom" onClose={onClose}>
        <div className={c("choices")}>
          <button type="button" className={c("choice")} onClick={() => setStep("join")} autoFocus>
            <Icon name="people" size={24} />
            <strong>Join a chatroom</strong>
            <span>A friend sent me an invite code</span>
          </button>
          <button type="button" className={c("choice")} onClick={() => setStep("create")}>
            <Icon name="plus" size={24} />
            <strong>Create a chatroom</strong>
            <span>Start a new one and invite my friends</span>
          </button>
        </div>
      </Modal>
    );
  }

  return (
    <Modal title={step === "create" ? "Create a chatroom" : "Join a chatroom"} onClose={onClose}>
      <form onSubmit={submit}>
        {step === "create" ? (
          <>
            <p>
              You get an invite code to give to your friends, and you approve everyone who asks
              to join.
            </p>
            <label>
              Chatroom name
              {/* Not cut to the longest name: a pasted invite code has to arrive whole to
                  be recognised. The core says if a real name is too long. */}
              <input
                key="name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="The group chat"
                autoFocus
              />
            </label>
          </>
        ) : (
          <>
            <p>Paste the invite code your friend sent you. They will be asked to let you in.</p>
            <label>
              Invite code
              <input
                key="code"
                className={c("mono")}
                value={code}
                onChange={(e) => setCode(e.target.value)}
                placeholder="The code your friend sent"
                spellCheck={false}
                autoFocus
              />
            </label>
          </>
        )}
        <FormError error={error} />
        <div className={c("actions")}>
          <button type="button" onClick={() => setStep("choose")}>
            Back
          </button>
          <button className={c("primary")} disabled={busy || !(step === "create" ? name : code).trim()}>
            {step === "create" ? "Create chatroom" : "Ask to join"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
