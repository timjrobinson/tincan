import { useSyncExternalStore } from "react";
import {
  appInfo,
  invoke,
  streamInfo,
  streamStart,
  streamStop,
  subscribe,
  type AppInfo,
  type AppState,
  type CoreEvent,
  type Message,
  type MyVoice,
  type Profile,
  type Room,
  type Settings,
  type StreamInfo,
} from "./api";

const PAGE = 80;

export type Thread = {
  items: Message[];
  /// The first page has been fetched.
  loaded: boolean;
  /// There may be older messages to page in.
  more: boolean;
  loading: boolean;
};

export type Theme = "dark" | "light";
export type Pane = "nav" | "members" | null;

export type Toast = { id: number; text: string; kind: "error" | "info" };

export type State = {
  ready: boolean;
  failed: string | null;
  me: Profile;
  rooms: Record<string, Room>;
  voice: MyVoice | null;
  speaking: Record<string, true>;
  roomId: string | null;
  /// The text channel last looked at in each room.
  channelByRoom: Record<string, number>;
  threads: Record<string, Thread>;
  /// Timestamp of the newest message known per channel, and of the newest one seen.
  latest: Record<string, number>;
  lastRead: Record<string, number>;
  toasts: Toast[];
  /// On a narrow screen, which of the side panels is slid in over the conversation.
  pane: Pane;
  theme: Theme;
  /// Version and update status. Null in the browser dev client.
  app: AppInfo | null;
  settings: Settings;
  /// What this computer can show of its screen, and the game it has noticed.
  screens: StreamInfo;
  /// The stream on screen: whose device, in which chatroom.
  watching: { room: string; device: string } | null;
};

let state: State = {
  ready: false,
  failed: null,
  me: { id: "", device: "", name: null, devices: 1 },
  rooms: {},
  voice: null,
  speaking: {},
  roomId: localStorage.getItem("tincan.room"),
  channelByRoom: readJson("tincan.channels"),
  threads: {},
  latest: {},
  lastRead: readJson("tincan.lastRead"),
  toasts: [],
  pane: null,
  theme: localStorage.getItem("tincan.theme") === "light" ? "light" : "dark",
  app: null,
  settings: {
    data_saver: false,
    auto_image_bytes: 8 * 1024 * 1024,
    image_cache_mb: 2048,
    ignored: [],
    muted_rooms: [],
    volumes: {},
    audio_out: "",
    audio_in: "",
    stream_height: 1440,
    stream_fps: 60,
  },
  screens: { supported: false, sources: [], game: null },
  watching: null,
};

function applyTheme(theme: Theme) {
  document.documentElement.dataset.theme = theme;
  document.querySelector('meta[name="color-scheme"]')?.setAttribute("content", theme);
}
applyTheme(state.theme);

export function setTheme(theme: Theme) {
  localStorage.setItem("tincan.theme", theme);
  applyTheme(theme);
  set({ theme });
}

function readJson(key: string) {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "{}") ?? {};
  } catch {
    return {};
  }
}

const listeners = new Set<() => void>();

function set(patch: Partial<State>) {
  state = { ...state, ...patch };
  listeners.forEach((l) => l());
}

export function useStore<T>(selector: (s: State) => T): T {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => selector(state),
  );
}

export const getState = () => state;
export const setPane = (pane: Pane) => set({ pane });
export const threadKey = (room: string, channel: number) => `${room}:${channel}`;

const byTime = (a: Message, b: Message) => a.ts - b.ts || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

let toastId = 0;
export function toast(text: string, kind: Toast["kind"] = "error") {
  const id = ++toastId;
  set({ toasts: [...state.toasts, { id, text, kind }] });
  setTimeout(() => set({ toasts: state.toasts.filter((t) => t.id !== id) }), 5000);
}

/// Runs a command, reporting a failure to the user instead of throwing.
export async function run<T = null>(cmd: string, args: object = {}): Promise<T | undefined> {
  try {
    return await invoke<T>(cmd, args);
  } catch (err) {
    toast(err instanceof Error ? err.message : String(err));
    return undefined;
  }
}

function firstTextChannel(room: Room | undefined) {
  return room?.channels.find((c) => c.kind === "text")?.id;
}

export function currentChannel(s: State): number | undefined {
  if (!s.roomId) return undefined;
  const room = s.rooms[s.roomId];
  const chosen = s.channelByRoom[s.roomId];
  if (room?.channels.some((c) => c.id === chosen && c.kind === "text")) return chosen;
  return firstTextChannel(room);
}

function markRead(key: string) {
  const latest = state.latest[key] ?? 0;
  if ((state.lastRead[key] ?? 0) >= latest) return;
  const lastRead = { ...state.lastRead, [key]: latest };
  localStorage.setItem("tincan.lastRead", JSON.stringify(lastRead));
  set({ lastRead });
}

function markCurrentRead() {
  const channel = currentChannel(state);
  if (state.roomId && channel !== undefined && document.hasFocus()) {
    markRead(threadKey(state.roomId, channel));
  }
}

export function isUnread(s: State, room: string, channel: number) {
  const key = threadKey(room, channel);
  return (s.latest[key] ?? 0) > (s.lastRead[key] ?? 0);
}

export function roomUnread(s: State, room: Room) {
  if (s.settings.muted_rooms.includes(room.id)) return false;
  return room.channels.some((c) => c.kind === "text" && isUnread(s, room.id, c.id));
}

/// Tells the core which chatroom is in front of the person. With data saver on, that is
/// the one it keeps connected.
function tellFocus() {
  const room = document.visibilityState === "visible" ? state.roomId : null;
  void invoke("set_focus", { room }).catch(() => {});
}

export function selectRoom(roomId: string | null) {
  if (roomId) localStorage.setItem("tincan.room", roomId);
  set({ roomId });
  tellFocus();
  ensureThread();
}

/// Changes some of the settings. The new ones come back from the core.
export async function updateSettings(patch: Partial<Settings>) {
  const settings = await run<Settings>("set_settings", { settings: patch });
  if (settings) set({ settings });
}

const toggled = (list: string[], id: string) =>
  list.includes(id) ? list.filter((x) => x !== id) : [...list, id];

/// Starts or stops ignoring a person: nothing of theirs is taken in while it lasts.
export const toggleIgnored = (person: string) =>
  updateSettings({ ignored: toggled(state.settings.ignored, person) });

export const toggleRoomMuted = (room: string) =>
  updateSettings({ muted_rooms: toggled(state.settings.muted_rooms, room) });

export const setVolume = (person: string, percent: number) =>
  updateSettings({ volumes: { ...state.settings.volumes, [person]: percent } });

function patchImage(room: string, hash: string, patch: { available: boolean; held: boolean }) {
  const threads = { ...state.threads };
  let found = false;
  for (const [key, thread] of Object.entries(threads)) {
    if (!key.startsWith(room)) continue;
    if (!thread.items.some((m) => m.image?.hash === hash)) continue;
    found = true;
    threads[key] = {
      ...thread,
      items: thread.items.map((m) =>
        m.image?.hash === hash ? { ...m, image: { ...m.image, ...patch } } : m,
      ),
    };
  }
  if (found) set({ threads });
}

/// Asks for an image that was held back for its size, its age, or being one of too many.
export async function fetchImage(room: string, hash: string) {
  // Marked as on its way first: it can arrive before the command has even returned.
  patchImage(room, hash, { available: false, held: false });
  const ok = await run("fetch_image", { room, hash });
  if (ok === undefined) patchImage(room, hash, { available: false, held: true });
}

/// An image that was here has been cleared out to make room. It can be asked for again.
export const imageGone = (room: string, hash: string) =>
  patchImage(room, hash, { available: false, held: true });

export function selectChannel(room: string, channel: number) {
  const channelByRoom = { ...state.channelByRoom, [room]: channel };
  localStorage.setItem("tincan.channels", JSON.stringify(channelByRoom));
  set({ channelByRoom, pane: null });
  ensureThread();
}

/// Loads the first page of the channel on screen if that has not happened yet.
function ensureThread() {
  const room = state.roomId;
  const channel = currentChannel(state);
  if (!room || channel === undefined) return;
  const key = threadKey(room, channel);
  if (!state.threads[key]?.loaded && !state.threads[key]?.loading) void loadPage(room, channel);
  markCurrentRead();
}

async function loadPage(room: string, channel: number) {
  const key = threadKey(room, channel);
  const thread = state.threads[key] ?? { items: [], loaded: false, more: true, loading: false };
  if (thread.loading || (thread.loaded && !thread.more)) return;
  set({ threads: { ...state.threads, [key]: { ...thread, loading: true } } });
  const oldest = thread.loaded ? thread.items[0] : undefined;
  let page: Message[] = [];
  try {
    page = await invoke<Message[]>("get_messages", {
      room,
      channel,
      before: oldest ? { ts: oldest.ts, id: oldest.id } : null,
      limit: PAGE,
    });
  } catch (err) {
    toast(String(err));
  }
  // Messages may have arrived while we were waiting.
  const now = state.threads[key] ?? thread;
  const known = new Set(now.items.map((m) => m.id));
  const items = [...page.filter((m) => !known.has(m.id)), ...now.items].sort(byTime);
  set({
    threads: {
      ...state.threads,
      [key]: { items, loaded: true, more: page.length === PAGE, loading: false },
    },
  });
  noteLatest(key, items.at(-1)?.ts);
  markCurrentRead();
}

export function loadOlder() {
  const channel = currentChannel(state);
  if (state.roomId && channel !== undefined) return loadPage(state.roomId, channel);
}

function noteLatest(key: string, ts: number | undefined) {
  if (ts !== undefined && ts > (state.latest[key] ?? 0)) {
    set({ latest: { ...state.latest, [key]: ts } });
  }
}

/// Finds the newest message in every text channel, so unread markers are right at startup.
async function probeLatest(room: Room) {
  if (room.status !== "joined") return;
  for (const c of room.channels) {
    if (c.kind !== "text") continue;
    const key = threadKey(room.id, c.id);
    if (state.latest[key] !== undefined) continue;
    try {
      const [last] = await invoke<Message[]>("get_messages", { room: room.id, channel: c.id, limit: 1 });
      noteLatest(key, last?.ts ?? 0);
    } catch {
      // Nothing to show an unread marker for.
    }
  }
}

async function loadScreens() {
  try {
    set({ screens: await streamInfo() });
  } catch {
    // Nothing to show with, then.
  }
}

/// Shows a screen to the voice channel: the one a game is on under its name, or the one
/// picked, or the main one.
export async function showScreen(source?: string, title?: string) {
  try {
    await streamStart(source, title);
  } catch (err) {
    toast(err instanceof Error ? err.message : String(err));
  }
}

export const stopShowing = () => streamStop().catch(() => {});

export function watchStream(room: string, device: string) {
  set({ watching: { room, device }, pane: null });
}

export function stopWatching() {
  if (state.watching) set({ watching: null });
}

function putRoom(room: Room) {
  set({ rooms: { ...state.rooms, [room.id]: room } });
  // What we were watching is over once they stop showing or leave the channel.
  const w = state.watching;
  if (w?.room === room.id && !room.voice.some((v) => v.id === w.device && v.stream !== null)) {
    stopWatching();
  }
  void probeLatest(room);
  if (!state.roomId || !state.rooms[state.roomId]) selectRoom(room.id);
  else if (room.id === state.roomId) ensureThread();
}

function onEvent(event: CoreEvent) {
  switch (event.type) {
    case "profile":
      set({ me: event.me });
      break;
    case "room":
      putRoom(event.room);
      break;
    case "room_removed": {
      const rooms = { ...state.rooms };
      delete rooms[event.room_id];
      const threads = Object.fromEntries(
        Object.entries(state.threads).filter(([k]) => !k.startsWith(event.room_id)),
      );
      set({ rooms, threads });
      if (state.roomId === event.room_id) selectRoom(Object.keys(rooms)[0] ?? null);
      break;
    }
    case "message": {
      const { room_id, message } = event;
      const key = threadKey(room_id, message.channel);
      const thread = state.threads[key];
      if (thread?.loaded && !thread.items.some((m) => m.id === message.id)) {
        const items = [...thread.items, message];
        const last = thread.items.at(-1);
        if (last && byTime(last, message) > 0) items.sort(byTime);
        set({ threads: { ...state.threads, [key]: { ...thread, items } } });
      }
      noteLatest(key, message.ts);
      if (message.author === state.me.id && message.kind === "text") markRead(key);
      else markCurrentRead();
      break;
    }
    case "image":
      // Show it wherever a loaded message was waiting for it.
      patchImage(event.room_id, event.hash, { available: true, held: false });
      break;
    case "settings":
      set({ settings: event.settings });
      break;
    case "my_voice":
      // Screens may have been plugged in since we last looked.
      if (event.voice && !state.voice) void loadScreens();
      if (!event.voice) stopWatching();
      set({ voice: event.voice, speaking: event.voice ? state.speaking : {} });
      break;
    case "game":
      set({ screens: { ...state.screens, game: event.game } });
      break;
    case "stream_error":
      toast(`Showing your screen stopped: ${event.message}`);
      break;
    case "stream_ended":
      if (state.watching?.device === event.device) {
        stopWatching();
        toast("The stream ended", "info");
      }
      break;
    case "speaking":
      set({ speaking: Object.fromEntries(event.ids.map((id) => [id, true as const])) });
      break;
    case "audio_error":
      toast(event.message);
      break;
    case "update_ready":
      if (state.app) set({ app: { ...state.app, update_ready: event.version } });
      break;
    case "resync":
      void refresh();
      break;
  }
}

async function refresh() {
  const app = await invoke<AppState>("get_state");
  const rooms = Object.fromEntries(app.rooms.map((r) => [r.id, r]));
  // Whatever was loaded may have holes in it now.
  set({
    me: app.me,
    rooms,
    voice: app.voice,
    settings: app.settings,
    threads: {},
    latest: {},
    ready: true,
    failed: null,
  });
  if (!state.roomId || !rooms[state.roomId]) selectRoom(app.rooms[0]?.id ?? null);
  else {
    tellFocus();
    ensureThread();
  }
  app.rooms.forEach((r) => void probeLatest(r));
}

export async function start() {
  try {
    await subscribe(onEvent);
    await refresh();
    set({ app: await appInfo().catch(() => null) });
    void loadScreens();
  } catch (err) {
    set({ failed: err instanceof Error ? err.message : String(err) });
  }
  window.addEventListener("focus", markCurrentRead);
  document.addEventListener("visibilitychange", tellFocus);
}
