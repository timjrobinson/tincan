// Small ways of putting things in words. No React.

import type { Room } from "../api/types";

export const shortId = (id: string) => `${id.slice(0, 6)}…${id.slice(-4)}`;

export function formatBytes(n: number) {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(n >= 10 * 1024 * 1024 ? 0 : 1)} MB`;
  return `${Math.max(1, Math.round(n / 1024))} KB`;
}

export function hueOf(id: string) {
  return parseInt(id.slice(0, 6) || "0", 16) % 360;
}

export function initials(name: string) {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters = words.length > 1 ? [words[0], words[1]] : [words[0] ?? "?"];
  return letters
    .map((w) => Array.from(w)[0] ?? "")
    .join("")
    .toUpperCase();
}

/// Looks up what a person is called in a chatroom. Someone not listed (a device that has
/// not proven whose it is, someone long gone) is shown by the start and end of their ID.
export function namesIn(room: Pick<Room, "members"> | undefined): (id: string) => string {
  const names = new Map(room?.members.map((m) => [m.id, m.name]));
  return (id) => names.get(id) ?? shortId(id);
}

/// The same across every chatroom this device is in.
export function nameAnywhere(rooms: Record<string, Room>, id: string): string {
  for (const room of Object.values(rooms)) {
    const member = room.members.find((m) => m.id === id);
    if (member) return member.name;
  }
  return shortId(id);
}

const byName = new Intl.Collator(undefined, { sensitivity: "base" });
export const compareNames = (a: string, b: string) => byName.compare(a, b);
