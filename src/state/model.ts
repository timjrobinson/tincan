// What the interface holds, and what it needs of the world around it. `Deps` is the only
// way the state layer reaches the core, the clock, storage or the window, so tests can
// hand it stand-ins and drive everything without a browser.

import type { ApiError, Invoke, Subscribe } from "../api/core";
import type { AppInfo, MyVoice, Profile, Room, Settings, StreamInfo } from "../api/types";
import type { Prefs, Theme } from "./prefs";
import type { Thread } from "./threads";

export type { Theme };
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
  /// The downloaded update is being installed.
  installing: boolean;
  settings: Settings;
  /// What this computer can show of its screen, and the game it has noticed.
  screens: StreamInfo;
  /// The stream on screen: whose device, in which chatroom.
  watching: { room: string; device: string } | null;
  /// Link codes of ours that a device has used.
  linked: Record<string, true>;
};

export type Deps = {
  invoke: Invoke;
  subscribe: Subscribe;
  shell: {
    appInfo(): Promise<AppInfo | null>;
    streamInfo(): Promise<StreamInfo>;
    streamStart(source?: string, title?: string): Promise<void>;
    streamStop(): Promise<void>;
    installUpdate(): Promise<void>;
  };
  prefs: Prefs;
  now(): number;
  /// The window has the keyboard, and is on screen at all.
  focused(): boolean;
  visible(): boolean;
  onFocus(fn: () => void): () => void;
  onVisibility(fn: () => void): () => void;
  /// Runs `fn` after `ms`. Returns nothing: these timers are never cancelled.
  later(fn: () => void, ms: number): void;
  applyTheme(theme: Theme): void;
};

/// How a command went. Failures have already been shown to the person.
export type Result<T> = { ok: true; value: T } | { ok: false; error: ApiError };

export const defaultSettings: Settings = {
  rev: 0,
  data_saver: false,
  auto_image_bytes: 8 * 1024 * 1024,
  image_cache_mb: 2048,
  ignored: [],
  muted_rooms: [],
  volumes: {},
  audio_out: "",
  audio_in: "",
  stream_height: 0,
  stream_fps: 60,
};

export function initialState(prefs: Prefs): State {
  return {
    ready: false,
    failed: null,
    me: { id: "", device: "", name: null, devices: 1 },
    rooms: {},
    voice: null,
    speaking: {},
    roomId: prefs.room(),
    channelByRoom: prefs.channels(),
    threads: {},
    latest: {},
    lastRead: prefs.lastRead(),
    toasts: [],
    pane: null,
    theme: prefs.theme(),
    app: null,
    installing: false,
    settings: defaultSettings,
    screens: { supported: false, sources: [], game: null },
    watching: null,
    linked: {},
  };
}
