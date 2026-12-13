// Unread markers. They live in the interface: for each channel, when its newest message
// was written (`latest`) and the newest one this person has had in front of them
// (`lastRead`, kept in localStorage). Pure.

import type { Room } from "../api/types";

export type Marks = { latest: Record<string, number>; lastRead: Record<string, number> };

export const threadKey = (room: string, channel: number) => `${room}:${channel}`;
export const inRoom = (key: string, room: string) => key.startsWith(`${room}:`);

export const isUnread = (m: Marks, room: string, channel: number) => {
  const key = threadKey(room, channel);
  return (m.latest[key] ?? 0) > (m.lastRead[key] ?? 0);
};

export function roomUnread(m: Marks, mutedRooms: string[], room: Room) {
  if (mutedRooms.includes(room.id)) return false;
  return room.channels.some((c) => c.kind === "text" && isUnread(m, room.id, c.id));
}

/// A newer message is known of. Null when that changes nothing.
export function noted(latest: Record<string, number>, key: string, ts: number | undefined) {
  if (ts === undefined || ts <= (latest[key] ?? 0)) return null;
  return { ...latest, [key]: ts };
}

/// Everything up to `ts` has been seen. Never moves backwards. Null when nothing changes.
export function read(lastRead: Record<string, number>, key: string, ts: number | undefined) {
  if (ts === undefined || ts <= (lastRead[key] ?? 0)) return null;
  return { ...lastRead, [key]: ts };
}

/// A message arrived that nobody was looking at, dated at or before what was last read
/// (it was written earlier and only got here now, or its author's clock is behind). Going
/// by the dates alone it would never show: move the mark back to just before it.
export function unseen(lastRead: Record<string, number>, key: string, ts: number) {
  if (ts > (lastRead[key] ?? 0)) return null;
  return { ...lastRead, [key]: ts - 1 };
}

/// Forgets a chatroom that is gone.
export const withoutRoom = <T>(map: Record<string, T>, room: string): Record<string, T> =>
  Object.fromEntries(Object.entries(map).filter(([k]) => !inRoom(k, room)));
