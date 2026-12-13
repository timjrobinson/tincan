import { useState } from "react";
import { invoke } from "../api/core";
import { useStore } from "../state";
import { CopyCode } from "../ui/CopyButton";
import { useAction } from "../ui/hooks";
import { FormError, Modal } from "../ui/Modal";
import { c } from "./classes";

/// The code to hand out, and for the device the chatroom was made on, who may use it.
export function Invite({ room: id, fresh, onClose }: { room: string; fresh?: boolean; onClose: () => void }) {
  const room = useStore((s) => s.rooms[id]);
  const [resetting, setResetting] = useState(false);
  const { busy, error, go } = useAction();
  if (!room) return null;
  return (
    <Modal title={fresh ? `${room.name} is ready` : `Invite people to ${room.name}`} onClose={onClose}>
      <p>
        Send this code to the people you want here. When they paste it into Tincan,{" "}
        {room.mine ? "you get" : "the owner gets"} a request to approve. The code alone does not
        let anyone in.
      </p>
      <CopyCode text={room.invite} />
      {room.is_owner ? (
        <>
          <p className={c("note")}>
            People can ask to join while Tincan is running on this device, where the chatroom's
            address lives, or on another of your devices standing in for it.
          </p>
          {/* A chatroom made a moment ago has nothing to pause or replace yet. */}
          {!fresh && (
            <>
              <label className={c("check")}>
                <input
                  type="checkbox"
                  checked={room.accepting}
                  disabled={busy}
                  onChange={(e) => {
                    const accepting = e.target.checked;
                    void go(() => invoke("set_accepting", { room: id, accepting }));
                  }}
                />
                <span>
                  Take requests to join
                  <small>
                    Switch this off and nobody new can ask. Your own and other members' new devices
                    still get in.
                  </small>
                </span>
              </label>
              <div className={c("row")}>
                <span>
                  {resetting
                    ? "The code above stops working, for everyone who has it."
                    : "If the code has got to people it should not have, replace it."}
                </span>
                {resetting ? (
                  <span className={c("pair")}>
                    <button type="button" className={c("small")} onClick={() => setResetting(false)}>
                      Keep it
                    </button>
                    <button
                      type="button"
                      className={c("small danger-fill")}
                      disabled={busy}
                      onClick={async () => {
                        if (await go(() => invoke("reset_invite", { room: id }))) setResetting(false);
                      }}
                    >
                      Replace
                    </button>
                  </span>
                ) : (
                  <button type="button" className={c("small")} onClick={() => setResetting(true)}>
                    New code
                  </button>
                )}
              </div>
              {room.declined > 0 && (
                <div className={c("row")}>
                  <span>
                    {room.declined === 1
                      ? "One declined device or person is turned away without asking you."
                      : `${room.declined} declined devices and people are turned away without asking you.`}
                  </span>
                  <button
                    type="button"
                    className={c("small")}
                    disabled={busy}
                    onClick={() => void go(() => invoke("forget_declined", { room: id }))}
                  >
                    Let them ask again
                  </button>
                </div>
              )}
              <FormError error={error} />
            </>
          )}
        </>
      ) : (
        <p className={c("note")}>
          {room.mine
            ? "This chatroom was made on another of your devices. Its code is replaced, and requests paused, there."
            : "If this code has stopped working, ask the owner for the current one."}
        </p>
      )}
      <div className={c("actions")}>
        <button type="button" onClick={onClose}>
          Done
        </button>
      </div>
    </Modal>
  );
}
