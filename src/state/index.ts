// The one running instance of the interface's state, wired to the real core, clock,
// storage and window, and the hook components read it with.

import { useRef, useSyncExternalStore } from "react";
import { invoke, subscribe } from "../api/core";
import { appInfo, installUpdate, streamInfo, streamStart, streamStop } from "../api/shell";
import { createApp } from "./app";
import type { State, Theme } from "./model";
import { createPrefs } from "./prefs";
import { shallowEqual } from "./store";
import { isUnread as unreadIn, roomUnread as roomUnreadIn } from "./unread";
import type { Room } from "../api/types";

function applyTheme(theme: Theme) {
  document.documentElement.dataset.theme = theme;
  document.querySelector('meta[name="color-scheme"]')?.setAttribute("content", theme);
}

function storage() {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

const listen = (target: EventTarget, type: string) => (fn: () => void) => {
  target.addEventListener(type, fn);
  return () => target.removeEventListener(type, fn);
};

export const app = createApp({
  invoke,
  subscribe,
  shell: { appInfo, streamInfo, streamStart, streamStop, installUpdate },
  prefs: createPrefs(storage()),
  now: () => Date.now(),
  focused: () => document.hasFocus(),
  visible: () => document.visibilityState === "visible",
  onFocus: listen(window, "focus"),
  onVisibility: listen(document, "visibilitychange"),
  later: (fn, ms) => void setTimeout(fn, ms),
  applyTheme,
});
applyTheme(app.store.get().theme);

/// Reads part of the state and re-renders when it changes. A selector that builds a new
/// array or object every time needs `shallow`, or it would never settle.
export function useStore<T>(selector: (s: State) => T, equal: (a: T, b: T) => boolean = Object.is): T {
  const last = useRef<{ value: T } | null>(null);
  return useSyncExternalStore(app.store.subscribe, () => {
    const next = selector(app.store.get());
    if (last.current && equal(last.current.value, next)) return last.current.value;
    last.current = { value: next };
    return next;
  });
}
export const shallow = shallowEqual as <T>(a: T, b: T) => boolean;

export const getState = app.store.get;
export const {
  start,
  toast,
  run,
  selectRoom,
  selectChannel,
  setPane,
  loadOlder,
  setAtBottom,
  setTheme,
  updateSettings,
  setIgnored,
  setRoomMuted,
  setVolume,
  fetchImage,
  imageGone,
  showScreen,
  showGame,
  stopShowing,
  watchStream,
  stopWatching,
  newWatch,
  installUpdate: installWaitingUpdate,
} = app;

export const isUnread = (s: State, room: string, channel: number) => unreadIn(s, room, channel);
export const roomUnread = (s: State, room: Room) => roomUnreadIn(s, s.settings.muted_rooms, room);
export { currentChannel } from "./history";
export { threadKey } from "./unread";
export type { Pane, State, Theme, Toast } from "./model";
export type { Thread } from "./threads";
