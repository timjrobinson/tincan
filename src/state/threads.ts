// One channel's messages as far as they have been loaded, and the rules for adding to
// them. Pure: every function takes a thread and returns the next one.
//
// Two things are kept apart on purpose. `items` is everything known, in order, wherever it
// came from: pages asked for, and messages that arrived by themselves. `cursor` is how far
// back the *pages* reach. A message from three days ago that syncs in late lands in
// `items`, but paging still goes on from the cursor, so nothing between is skipped.

import type { Message } from "../api/types";

export type Cursor = { ts: number; id: string };

export type Thread = {
  items: Message[];
  /// The first page has been fetched.
  loaded: boolean;
  /// There may be older messages to page in.
  more: boolean;
  loading: boolean;
  /// Why the last request failed. Cleared by the next one. The thread is otherwise as it
  /// was, so asking again picks up where this left off.
  error: string | null;
  /// The oldest message of the last page the core returned: where the next page ends.
  cursor: Cursor | null;
};

export const emptyThread: Thread = {
  items: [],
  loaded: false,
  more: true,
  loading: false,
  error: null,
  cursor: null,
};

/// The order messages are shown in, which is also the order the core pages them in.
export const byTime = (a: Cursor, b: Cursor) => a.ts - b.ts || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

/// Whether there is anything to ask for.
export const canLoad = (t: Thread) => !t.loading && (!t.loaded || t.more);

/// What to pass as `before` in the next `get_messages`.
export const nextBefore = (t: Thread): Cursor | null => (t.loaded ? t.cursor : null);

export const beginLoad = (t: Thread): Thread => ({ ...t, loading: true, error: null });

function merge(items: Message[], added: Message[]): Message[] {
  const known = new Set(items.map((m) => m.id));
  const fresh = added.filter((m) => !known.has(m.id));
  if (!fresh.length) return items;
  return [...items, ...fresh].sort(byTime);
}

/// A page came back. `size` is how many were asked for: fewer means that was the last.
export function pageLoaded(t: Thread, page: Message[], size: number): Thread {
  const oldest = page.reduce<Message | null>((min, m) => (!min || byTime(m, min) < 0 ? m : min), null);
  return {
    items: merge(t.items, page),
    loaded: true,
    more: page.length >= size,
    loading: false,
    error: null,
    cursor: oldest ? { ts: oldest.ts, id: oldest.id } : t.cursor,
  };
}

export const pageFailed = (t: Thread, error: string): Thread => ({ ...t, loading: false, error });

/// A message arrived by itself. Kept if the thread is loaded or its first page is on the
/// way (the page may have been read before this message was stored); otherwise the first
/// page will bring it.
export function received(t: Thread, message: Message): Thread {
  if (!t.loaded && !t.loading) return t;
  const items = merge(t.items, [message]);
  return items === t.items ? t : { ...t, items };
}

/// Lets go of all but the newest `keep` messages of a thread nobody is looking at. Paging
/// starts again from the oldest one kept.
export function trimmed(t: Thread, keep: number): Thread {
  if (t.loading || t.items.length <= keep) return t;
  const items = t.items.slice(-keep);
  return { ...t, items, more: true, cursor: { ts: items[0].ts, id: items[0].id } };
}

export const newestTs = (t: Thread | undefined): number | undefined => t?.items.at(-1)?.ts;

/// Changes the picture with this hash wherever it appears.
export function withImage(t: Thread, hash: string, patch: { available: boolean; held: boolean }): Thread {
  if (!t.items.some((m) => m.image?.hash === hash)) return t;
  return {
    ...t,
    items: t.items.map((m) => (m.image?.hash === hash ? { ...m, image: { ...m.image, ...patch } } : m)),
  };
}
