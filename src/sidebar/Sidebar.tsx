import type { Room } from "../api/types";
import { Channels } from "./Channels";
import { RoomHeader } from "./RoomHeader";
import { UpdateBar } from "./UpdateBar";
import { UserPanel } from "./UserPanel";
import { VoiceBar } from "./VoiceBar";

export function Sidebar({ room, hidden }: { room: Room | undefined; hidden?: boolean }) {
  return (
    <aside className="sidebar" inert={hidden}>
      {room ? <RoomHeader room={room} /> : <header className="room-header static">Tincan</header>}
      <div className="channels">{room?.status === "joined" && <Channels room={room} />}</div>
      <VoiceBar />
      <UpdateBar />
      <UserPanel />
    </aside>
  );
}
