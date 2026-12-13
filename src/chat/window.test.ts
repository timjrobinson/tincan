import { expect, test } from "vitest";
import { msg } from "../state/testing";
import { covers, estimate, heightKey, rowAt, rowsOf, sliceAround, topOf, windowOf, type Row } from "./window";

const MIN = 60_000;
// Noon, so that a few minutes either way stay within the day wherever the test runs.
const noon = new Date(2026, 4, 10, 12).getTime();
const DAY = 24 * 60 * MIN;
const shape = (rows: Row[]) => rows.map((r) => (r.kind === "msg" ? `${r.m.id}${r.head ? "*" : ""}` : `${r.kind}:${r.m.id}`));

test("rows: a line for each day, and one head for each run by one person", () => {
  const rows = rowsOf([
    msg(1, noon),
    msg(2, noon + MIN),
    // Too long after: a new run.
    msg(3, noon + 7 * MIN),
    msg(4, noon + 8 * MIN, { author: "b" }),
    msg(5, noon + 9 * MIN, { kind: "system", text: "joined" }),
    // After a notice the same person starts again.
    msg(6, noon + 10 * MIN, { author: "b" }),
    msg(7, noon + DAY),
    msg(8, noon + DAY + MIN),
  ]);
  expect(shape(rows)).toEqual(["day:a:1", "a:1*", "a:2", "a:3*", "a:4*", "system:a:5", "a:6*", "day:a:7", "a:7*", "a:8"]);
  expect(rowsOf([])).toEqual([]);
  // Every row has its own key.
  expect(new Set(rows.map((r) => r.key)).size).toBe(rows.length);
});

test("rows: older messages arriving change the day line and the head of what was first, and their height is asked for afresh", () => {
  const later = [msg(5, noon + 2 * MIN), msg(6, noon + 3 * MIN)];
  const before = rowsOf(later);
  const after = rowsOf([msg(4, noon + MIN), ...later]);
  expect(shape(before)).toEqual(["day:a:5", "a:5*", "a:6"]);
  expect(shape(after)).toEqual(["day:a:4", "a:4*", "a:5", "a:6"]);
  // The message keeps its key, so the view can be held by it...
  expect(before[1].key).toBe(after[2].key);
  // ...but not its remembered height.
  expect(heightKey(before[1])).not.toBe(heightKey(after[2]));
  expect(heightKey(before[2])).toBe(heightKey(after[3]));
});

test("estimates: more for a head, for more text, and exactly the box for a picture", () => {
  const [day, head, tail] = rowsOf([msg(1, noon), msg(2, noon + MIN)]);
  expect(estimate(day, 700)).toBeGreaterThan(20);
  expect(estimate(head, 700)).toBeGreaterThan(estimate(tail, 700));
  const row = (more: object): Row => ({ kind: "msg", key: "k", head: false, m: msg(1, noon, more) });
  const short = estimate(row({ text: "hi" }), 700);
  const long = estimate(row({ text: "word ".repeat(200) }), 700);
  expect(long).toBeGreaterThan(short * 5);
  // Narrower, the same words take more lines.
  expect(estimate(row({ text: "word ".repeat(200) }), 300)).toBeGreaterThan(long);
  expect(estimate(row({ text: "a\nb\nc\nd" }), 700)).toBeGreaterThan(short * 3);
  // A long message is cut short until it is opened out.
  const huge = "line\n".repeat(500);
  expect(estimate(row({ text: huge }), 700)).toBeLessThan(estimate(row({ text: huge }), 700, true) / 5);
  const image = { hash: "h", width: 800, height: 600, size: 1, available: true, held: false, thumb: null };
  const picture = estimate(row({ text: "", image }), 700);
  expect(picture).toBeGreaterThanOrEqual(315);
  expect(picture).toBeLessThan(315 + 20);
  // Whatever the sender claimed, it is bounded.
  expect(estimate(row({ text: "", image: { ...image, width: 1, height: 1e9 } }), 700)).toBeLessThan(400);
  for (const r of [day, head, tail]) expect(Number.isFinite(estimate(r, 0))).toBe(true);
});

test("window: the rows that cover a stretch, and the space left above and below", () => {
  const h = [10, 20, 30, 40, 50];
  expect(windowOf(h, 0, 150)).toEqual({ start: 0, end: 5, before: 0, after: 0 });
  expect(windowOf(h, 10, 30)).toEqual({ start: 1, end: 2, before: 10, after: 120 });
  // A row that is only partly in the stretch is drawn whole.
  expect(windowOf(h, 15, 61)).toEqual({ start: 1, end: 4, before: 10, after: 50 });
  // Beyond either end: the nearest row, never nothing.
  expect(windowOf(h, -500, -400)).toEqual({ start: 0, end: 1, before: 0, after: 140 });
  expect(windowOf(h, 900, 1000)).toEqual({ start: 4, end: 5, before: 100, after: 0 });
  expect(windowOf([], 0, 100)).toEqual({ start: 0, end: 0, before: 0, after: 0 });
  expect(windowOf([0, 0, 7], 0, 5)).toMatchObject({ end: 3 });
});

test("window: what is drawn and the space around it always add up to the whole", () => {
  let seed = 3;
  const random = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
  for (let round = 0; round < 500; round++) {
    const h = Array.from({ length: 1 + random(60) }, () => random(5) === 0 ? 0 : 1 + random(400) + random(4) / 4);
    const total = h.reduce((a, b) => a + b, 0);
    const top = random(Math.ceil(total) + 400) - 200;
    const bottom = top + random(900);
    const s = windowOf(h, top, bottom);
    const drawn = h.slice(s.start, s.end).reduce((a, b) => a + b, 0);
    expect(s.end).toBeGreaterThan(s.start);
    expect(s.before).toBeCloseTo(topOf(h, s.start), 6);
    expect(s.before + drawn + s.after).toBeCloseTo(total, 6);
    // Everything of the stretch that exists is covered.
    if (s.start > 0) expect(s.before).toBeLessThanOrEqual(Math.max(top, 0) + 1e-9);
    if (s.end < h.length) expect(s.before + drawn).toBeGreaterThanOrEqual(bottom - 1e-9);
    // A larger stretch never draws less.
    expect(covers(windowOf(h, top - 100, bottom + 100), s)).toBe(true);
  }
});

test("where a row begins, and which row is at a place", () => {
  const h = [10, 20, 30];
  expect([0, 1, 2, 3, 9].map((i) => topOf(h, i))).toEqual([0, 10, 30, 60, 60]);
  expect(rowAt(h, 0)).toEqual({ index: 0, into: 0 });
  expect(rowAt(h, 9.5)).toEqual({ index: 0, into: 9.5 });
  expect(rowAt(h, 10)).toEqual({ index: 1, into: 0 });
  expect(rowAt(h, 59)).toEqual({ index: 2, into: 29 });
  // Outside them all: the nearest, with how far out.
  expect(rowAt(h, 100)).toEqual({ index: 2, into: 70 });
  expect(rowAt(h, -5)).toEqual({ index: 0, into: -5 });
  expect(rowAt([], 0)).toBeNull();
});

test("the slice around a held row: the end with nothing held, the row's surroundings otherwise", () => {
  const h = new Array(100).fill(50);
  // At the end, a screen of 200 with 100 beyond: the last 300 (and nothing below to add).
  expect(sliceAround(h, -1, 0, 200, 100)).toEqual({ start: 94, end: 100, before: 4700, after: 0 });
  // Row 40 sits 20 below the top of the screen: the screen shows 1980..2180.
  expect(sliceAround(h, 40, 20, 200, 0)).toEqual({ start: 39, end: 44, before: 1950, after: 2800 });
  // Half out of sight above the top.
  expect(sliceAround(h, 40, -25, 200, 0)).toMatchObject({ start: 40, end: 45 });
  // More beyond the screen draws more, and covers what less would.
  expect(covers(sliceAround(h, 40, 20, 200, 1000), sliceAround(h, 40, 20, 200, 300))).toBe(true);
  expect(covers(sliceAround(h, 40, 20, 200, 300), sliceAround(h, 40, 20, 200, 1000))).toBe(false);
  // Fewer rows than fill the screen: all of them.
  expect(sliceAround([50, 50], -1, 0, 600, 300)).toEqual({ start: 0, end: 2, before: 0, after: 0 });
});
