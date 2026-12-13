// Loading a channel's messages and keeping track of what has been read.
//
// Every request for a page is numbered. Whatever retires a thread (a resync, the chatroom
// going away, the thread being let go) forgets the number, and a page that comes back to
// find its number gone is dropped. That is the whole defence against old answers arriving
// late, so anything new that clears threads must go through `reset` or `dropRoom`.

import { errorText } from "../api/core";
import type { Message, Room } from "../api/types";
import { PAGE } from "../limits";
import type { Deps, State } from "./model";
import type { Store } from "./store";
import {
  beginLoad,
  canLoad,
  emptyThread,
  newestTs,
  nextBefore,
  pageFailed,
  pageLoaded,
  received,
  trimmed,
  withImage,
  type Thread,
} from "./threads";
import { inRoom, noted, read, threadKey, unseen, withoutRoom } from "./unread";

/// Threads kept besides the one on screen. The least recently opened go first.
const KEEP_THREADS = 8;

export function currentChannel(s: Pick<State, "roomId" | "rooms" | "channelByRoom">): number | undefined {
  if (!s.roomId) return undefined;
  const room = s.rooms[s.roomId];
  const chosen = s.channelByRoom[s.roomId];
  if (room?.channels.some((c) => c.id === chosen && c.kind === "text")) return chosen;
  return room?.channels.find((c) => c.kind === "text")?.id;
}

export function createHistory(store: Store<State>, deps: Deps) {
  const requests = new Map<string, number>();
  let lastRequest = 0;
  /// Threads in the order they were last opened, oldest first.
  let opened: string[] = [];
  /// The conversation is scrolled to its end, so what arrives is in view.
  let atBottom = true;

  const put = (key: string, thread: Thread) =>
    store.set({ threads: { ...store.get().threads, [key]: thread } });

  const currentKey = () => {
    const s = store.get();
    const channel = currentChannel(s);
    return s.roomId && channel !== undefined ? threadKey(s.roomId, channel) : null;
  };

  function noteLatest(key: string, ts: number | undefined) {
    const latest = noted(store.get().latest, key, ts);
    if (latest) store.set({ latest });
  }

  function setLastRead(lastRead: Record<string, number> | null) {
    if (!lastRead) return;
    deps.prefs.setLastRead(lastRead);
    store.set({ lastRead });
  }

  /// Marks the channel on screen as read, as far as it has been loaded, if the person
  /// can be taken to have seen it: the window has the keyboard and the end is in view.
  function markCurrentRead() {
    const key = currentKey();
    if (!key || !atBottom || !deps.focused()) return;
    const thread = store.get().threads[key];
    if (thread?.loaded) setLastRead(read(store.get().lastRead, key, newestTs(thread)));
  }

  async function loadPage(room: string, channel: number) {
    const key = threadKey(room, channel);
    const thread = store.get().threads[key] ?? emptyThread;
    if (!canLoad(thread)) return;
    const id = ++lastRequest;
    requests.set(key, id);
    put(key, beginLoad(thread));
    let page: Message[];
    try {
      page = await deps.invoke<Message[]>("get_messages", {
        room,
        channel,
        before: nextBefore(thread),
        limit: PAGE,
      });
    } catch (err) {
      if (requests.get(key) !== id) return;
      requests.delete(key);
      put(key, pageFailed(store.get().threads[key] ?? thread, errorText(err)));
      return;
    }
    // Retired while we were waiting: this answer describes something that is gone.
    if (requests.get(key) !== id) return;
    requests.delete(key);
    const next = pageLoaded(store.get().threads[key] ?? thread, page, PAGE);
    put(key, next);
    noteLatest(key, newestTs(next));
    markCurrentRead();
  }

  /// Lets go of what nobody is looking at: long threads are cut back to a page, and
  /// only the most recently opened few are kept at all.
  function tidy(current: string) {
    opened = [...opened.filter((k) => k !== current), current];
    const threads = { ...store.get().threads };
    let changed = false;
    for (const key of Object.keys(threads)) {
      if (key === current) continue;
      const cut = trimmed(threads[key], PAGE);
      if (cut !== threads[key]) {
        threads[key] = cut;
        changed = true;
      }
    }
    while (opened.length > KEEP_THREADS + 1) {
      const gone = opened.shift()!;
      requests.delete(gone);
      if (gone in threads) {
        delete threads[gone];
        changed = true;
      }
    }
    if (changed) store.set({ threads });
  }

  return {
    noteLatest,
    markCurrentRead,

    /// Takes each text channel's newest message time from a chatroom snapshot.
    noteRoom(room: Room) {
      let latest = store.get().latest;
      for (const c of room.channels) {
        if (c.kind === "text") latest = noted(latest, threadKey(room.id, c.id), c.latest_ts) ?? latest;
      }
      if (latest !== store.get().latest) store.set({ latest });
    },

    /// Loads the first page of the channel on screen if that has not happened yet.
    /// `retry` asks again after a failure: for when the person opens the channel, not
    /// for every background event.
    ensure(retry: boolean) {
      const s = store.get();
      const channel = currentChannel(s);
      if (!s.roomId || channel === undefined) return;
      const key = threadKey(s.roomId, channel);
      if (opened.at(-1) !== key) tidy(key);
      const thread = s.threads[key];
      if (!thread?.loaded && !thread?.loading && (retry || !thread?.error)) void loadPage(s.roomId, channel);
      markCurrentRead();
    },

    /// Pages in older messages of the channel on screen, or asks again after a failure.
    loadOlder() {
      const s = store.get();
      const channel = currentChannel(s);
      if (s.roomId && channel !== undefined) return loadPage(s.roomId, channel);
    },

    setAtBottom(now: boolean) {
      if (atBottom === now) return;
      atBottom = now;
      if (now) markCurrentRead();
    },

    /// A message arrived by itself.
    receive(room: string, message: Message) {
      const s = store.get();
      const key = threadKey(room, message.channel);
      const thread = s.threads[key];
      if (thread) {
        const next = received(thread, message);
        if (next !== thread) put(key, next);
      }
      noteLatest(key, message.ts);
      if (message.author === s.me.id && message.kind === "text") {
        // Writing here, on any of our devices, is having read what came before.
        setLastRead(read(store.get().lastRead, key, store.get().latest[key]));
      } else if (key === currentKey() && atBottom && deps.focused()) {
        markCurrentRead();
      } else {
        setLastRead(unseen(store.get().lastRead, key, message.ts));
      }
    },

    patchImage(room: string, hash: string, patch: { available: boolean; held: boolean }) {
      const threads = { ...store.get().threads };
      let found = false;
      for (const [key, thread] of Object.entries(threads)) {
        if (!inRoom(key, room)) continue;
        const next = withImage(thread, hash, patch);
        if (next !== thread) {
          threads[key] = next;
          found = true;
        }
      }
      if (found) store.set({ threads });
    },

    /// Everything loaded may have holes in it now: start over. Returns the patch rather
    /// than applying it, so it lands together with the new snapshot.
    reset(): Pick<State, "threads" | "latest"> {
      requests.clear();
      opened = [];
      return { threads: {}, latest: {} };
    },

    /// A chatroom is gone: its threads, their requests and its marks go with it.
    dropRoom(room: string): Pick<State, "threads" | "latest" | "lastRead" | "channelByRoom"> {
      for (const key of [...requests.keys()]) if (inRoom(key, room)) requests.delete(key);
      opened = opened.filter((k) => !inRoom(k, room));
      const s = store.get();
      const lastRead = withoutRoom(s.lastRead, room);
      const channelByRoom = { ...s.channelByRoom };
      delete channelByRoom[room];
      deps.prefs.setLastRead(lastRead);
      deps.prefs.setChannels(channelByRoom);
      return {
        threads: withoutRoom(s.threads, room),
        latest: withoutRoom(s.latest, room),
        lastRead,
        channelByRoom,
      };
    },
  };
}
