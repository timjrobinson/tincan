import type { ReactNode } from "react";
import type { Message, Room } from "../api/types";
import { Avatar } from "../ui/Avatar";
import { namesIn } from "../ui/format";
import { Who } from "../ui/Who";
import { Picture } from "./Picture";
import { Text } from "./Text";

const GROUP_GAP = 5 * 60 * 1000;
const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const dayFmt = new Intl.DateTimeFormat(undefined, {
  weekday: "long",
  month: "long",
  day: "numeric",
  year: "numeric",
});

function dayLabel(ts: number) {
  const day = new Date(ts).toDateString();
  const now = new Date();
  if (day === now.toDateString()) return "Today";
  now.setDate(now.getDate() - 1);
  if (day === now.toDateString()) return "Yesterday";
  return dayFmt.format(ts);
}

/// The messages of a channel, oldest first, with a line where the day changes and each
/// person's run of messages gathered under their name.
export function MessageList({
  room,
  items,
  onOpen,
}: {
  room: Room;
  items: Message[];
  onOpen: (hash: string) => void;
}) {
  const nameOf = namesIn(room);
  const rows: ReactNode[] = [];
  let prev: Message | undefined;
  for (const m of items) {
    const newDay = !prev || new Date(prev.ts).toDateString() !== new Date(m.ts).toDateString();
    if (newDay) {
      rows.push(
        <div className="day" key={`day-${m.id}`}>
          <span>{dayLabel(m.ts)}</span>
        </div>,
      );
    }
    const name = nameOf(m.author);
    if (m.kind === "system") {
      rows.push(
        <div className="system" key={m.id}>
          <Who id={m.author} name={name}>
            <strong>{name}</strong>
          </Who>{" "}
          {m.text === "joined" ? "joined the chatroom" : "was removed from the chatroom"}
          <time>{timeFmt.format(m.ts)}</time>
        </div>,
      );
    } else {
      const head =
        newDay || !prev || prev.kind !== "text" || prev.author !== m.author || m.ts - prev.ts > GROUP_GAP;
      rows.push(
        <div className={`msg${head ? " head" : ""}`} key={m.id}>
          {head ? (
            <Who id={m.author} name={name}>
              <Avatar id={m.author} name={name} size={38} />
            </Who>
          ) : (
            <time className="gutter">{timeFmt.format(m.ts)}</time>
          )}
          <div className="body">
            {head && (
              <div className="meta">
                <Who id={m.author} name={name}>
                  <strong>{name}</strong>
                </Who>
                <time>{timeFmt.format(m.ts)}</time>
              </div>
            )}
            {m.image && <Picture room={room.id} image={m.image} onOpen={onOpen} />}
            {m.text && <Text text={m.text} />}
          </div>
        </div>,
      );
    }
    prev = m;
  }
  return <>{rows}</>;
}
