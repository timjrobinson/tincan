// What the interface remembers on this device between runs, in localStorage: the chatroom
// and channels last open, what has been read, the theme. Storage can be missing, full or
// hold anything (it is shared with whatever else ran on this origin), so every read is
// checked and every write may quietly fail: forgetting is better than not starting.

export type Theme = "dark" | "light";
export type Storage = { getItem(key: string): string | null; setItem(key: string, value: string): void };

export type Prefs = ReturnType<typeof createPrefs>;

function numbers(value: unknown): Record<string, number> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  return Object.fromEntries(
    Object.entries(value).filter((e): e is [string, number] => typeof e[1] === "number" && Number.isFinite(e[1])),
  );
}

export function createPrefs(storage: Storage | null) {
  const read = (key: string) => {
    try {
      return storage?.getItem(key) ?? null;
    } catch {
      return null;
    }
  };
  const write = (key: string, value: string) => {
    try {
      storage?.setItem(key, value);
    } catch {
      // Private browsing, or full. It is only a convenience.
    }
  };
  const json = (key: string) => {
    try {
      return JSON.parse(read(key) ?? "{}");
    } catch {
      return {};
    }
  };
  return {
    room: () => read("tincan.room"),
    setRoom: (id: string) => write("tincan.room", id),
    channels: () => numbers(json("tincan.channels")),
    setChannels: (map: Record<string, number>) => write("tincan.channels", JSON.stringify(map)),
    lastRead: () => numbers(json("tincan.lastRead")),
    setLastRead: (map: Record<string, number>) => write("tincan.lastRead", JSON.stringify(map)),
    theme: (): Theme => (read("tincan.theme") === "light" ? "light" : "dark"),
    setTheme: (theme: Theme) => write("tincan.theme", theme),
  };
}
