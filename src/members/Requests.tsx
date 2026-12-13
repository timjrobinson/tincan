import type { JoinRequest, Room } from "../api/types";
import { invoke } from "../api/core";
import { Avatar } from "../ui/Avatar";
import { useAction } from "../ui/hooks";
import { FormError } from "../ui/Modal";
import { Who } from "../ui/Who";
import { c } from "./classes";

/// People asking to be let in. The owner sees these on every one of their devices.
export function Requests({ room }: { room: Room }) {
  if (!room.join_requests.length) return null;
  return (
    <section className={c("requests")}>
      <h3>Wants to join — {room.join_requests.length}</h3>
      {room.join_requests.map((r) => (
        <Request key={r.id} room={room.id} request={r} />
      ))}
    </section>
  );
}

function Request({ room, request }: { room: string; request: JoinRequest }) {
  const { busy, error, go } = useAction();
  const answer = (cmd: "approve_join" | "deny_join") => () =>
    go(() => invoke(cmd, { room, requester: request.id }));
  return (
    <div className={c("request")}>
      <Who id={request.person} name={request.name} className={c("request-who")}>
        <Avatar id={request.person} name={request.name} size={30} />
        <span className={c("name")}>{request.name}</span>
      </Who>
      <div className={c("request-actions")}>
        <button type="button" className={c("primary small")} disabled={busy} onClick={answer("approve_join")}>
          Approve
        </button>
        <button
          type="button"
          className={c("small")}
          disabled={busy}
          data-tip="They will not be able to ask again"
          onClick={answer("deny_join")}
        >
          Decline
        </button>
      </div>
      <FormError error={error} />
    </div>
  );
}
