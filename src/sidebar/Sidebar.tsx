import type { Room } from "../api/types";
import { Channels } from "./Channels";
import { RoomHeader } from "./RoomHeader";
import { UpdateBar } from "./UpdateBar";
import { UserPanel } from "./UserPanel";
import { VoiceBar } from "./VoiceBar";
import { c } from "./classes";

export function Sidebar({ room, hidden }: { room: Room | undefined; hidden?: boolean }) {
  return (
    <aside className={c("sidebar")} inert={hidden}>
      {room ? <RoomHeader room={room} /> : <header className={c("room-header static")}>Tincan</header>}
      <div className={c("channels")}>{room?.status === "joined" && <Channels room={room} />}</div>
      <VoiceBar />
      <UpdateBar />
      <UserPanel />
    </aside>
  );
}
