import { expect, test } from "vitest";
import { msg } from "./testing";
import {
  beginLoad,
  byTime,
  canLoad,
  emptyThread,
  nextBefore,
  pageFailed,
  pageLoaded,
  received,
  trimmed,
  withImage,
} from "./threads";

const ids = (items: { id: string }[]) => items.map((m) => m.id);

test("the first page loads and says whether there is more", () => {
  const t = pageLoaded(beginLoad(emptyThread), [msg(1), msg(2)], 2);
  expect(ids(t.items)).toEqual(["a:1", "a:2"]);
  expect(t).toMatchObject({ loaded: true, more: true, loading: false, cursor: { ts: 1, id: "a:1" } });
  expect(pageLoaded(beginLoad(emptyThread), [msg(1)], 2).more).toBe(false);
});

test("a message that arrives while the first page loads is kept and merged", () => {
  let t = beginLoad(emptyThread);
  t = received(t, msg(2));
  t = pageLoaded(t, [msg(1)], 80);
  expect(ids(t.items)).toEqual(["a:1", "a:2"]);
});

test("a message for a thread nobody has opened is left for its first page", () => {
  expect(received(emptyThread, msg(1))).toBe(emptyThread);
});

test("a late old message does not move the paging cursor", () => {
  const page = Array.from({ length: 80 }, (_, i) => msg(101 + i));
  let t = pageLoaded(beginLoad(emptyThread), page, 80);
  t = received(t, msg(12));
  expect(t.items[0].id).toBe("a:12");
  // Paging goes on from the oldest message the core returned, not the oldest one known.
  expect(nextBefore(t)).toEqual({ ts: 101, id: "a:101" });
  const older = Array.from({ length: 80 }, (_, i) => msg(21 + i));
  t = pageLoaded(beginLoad(t), older, 80);
  expect(nextBefore(t)).toEqual({ ts: 21, id: "a:21" });
  expect(t.items.length).toBe(161);
});

test("a failure keeps the thread as it was, to be asked for again", () => {
  const first = pageFailed(beginLoad(emptyThread), "offline");
  expect(first).toMatchObject({ loaded: false, more: true, loading: false, error: "offline" });
  expect(canLoad(first)).toBe(true);
  const loaded = pageLoaded(beginLoad(emptyThread), [msg(5), msg(6)], 2);
  const failed = pageFailed(beginLoad(loaded), "offline");
  expect(failed.cursor).toEqual(loaded.cursor);
  expect(ids(failed.items)).toEqual(["a:5", "a:6"]);
  expect(beginLoad(failed).error).toBeNull();
});

test("an empty page is the end, and is not a failure", () => {
  const t = pageLoaded(beginLoad(emptyThread), [], 80);
  expect(t).toMatchObject({ loaded: true, more: false, error: null, cursor: null });
  expect(canLoad(t)).toBe(false);
});

test("equal timestamps are ordered by ID, the same every time", () => {
  const a = msg(1, 50);
  const b = { ...msg(2, 50), id: "b:1" };
  const c = { ...msg(3, 50), id: "a:9" };
  const t = pageLoaded(beginLoad(emptyThread), [b, c, a], 80);
  expect(ids(t.items)).toEqual(["a:1", "a:9", "b:1"]);
  expect(byTime(a, a)).toBe(0);
  // Receiving one again changes nothing.
  expect(received(t, b)).toBe(t);
});

test("trimming keeps the newest and pages on from the oldest kept", () => {
  const t = pageLoaded(beginLoad(emptyThread), Array.from({ length: 200 }, (_, i) => msg(i + 1)), 200);
  const cut = trimmed({ ...t, more: false }, 80);
  expect(cut.items.length).toBe(80);
  expect(cut.items[0].id).toBe("a:121");
  expect(cut).toMatchObject({ more: true, cursor: { ts: 121, id: "a:121" } });
  expect(trimmed(cut, 80)).toBe(cut);
});

test("a picture's state changes wherever it appears", () => {
  const image = { hash: "h", width: 1, height: 1, size: 1, available: false, held: true, thumb: null };
  const t = pageLoaded(beginLoad(emptyThread), [msg(1, 1, { image }), msg(2)], 80);
  const next = withImage(t, "h", { available: true, held: false });
  expect(next.items[0].image).toMatchObject({ available: true, held: false });
  expect(withImage(t, "other", { available: true, held: false })).toBe(t);
});
