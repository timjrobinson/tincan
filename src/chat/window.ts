// Which part of a long conversation is drawn. Only the rows near what is on screen are in
// the page; the rest is two stretches of empty space, above and below, as tall as the
// rows they stand for. This file is the arithmetic, with no page in it: what the rows
// are, how tall one probably is before it has been drawn, and which rows cover a given
// stretch. `MessageList.tsx` measures, scrolls and draws.

import type { Message } from "../api/types";
import { isLong, LONG_CHARS, LONG_LINES, tidy } from "./linkify";
import { pictureBox } from "./pictureBox";

/// Messages by one person this close together are gathered under one name.
export const GROUP_GAP = 5 * 60 * 1000;

export type Row =
  /// A line where the day changes, above the message `m`.
  | { kind: "day"; key: string; m: Message }
  | { kind: "system"; key: string; m: Message }
  /// `head`: it begins a run, so it shows who wrote it.
  | { kind: "msg"; key: string; m: Message; head: boolean };

const sameDay = (a: number, b: number) => new Date(a).toDateString() === new Date(b).toDateString();

/// The rows of a conversation, oldest first: its messages, a line before the first one of
/// each day, and each person's run of messages marked where it begins.
export function rowsOf(items: readonly Message[]): Row[] {
  const rows: Row[] = [];
  let prev: Message | undefined;
  for (const m of items) {
    const newDay = !prev || !sameDay(prev.ts, m.ts);
    if (newDay) rows.push({ kind: "day", key: `day-${m.id}`, m });
    if (m.kind === "system") rows.push({ kind: "system", key: m.id, m });
    else {
      const head =
        newDay || !prev || prev.kind !== "text" || prev.author !== m.author || m.ts - prev.ts > GROUP_GAP;
      rows.push({ kind: "msg", key: m.id, m, head });
    }
    prev = m;
  }
  return rows;
}

/// What a measured height is remembered under. A message that stops being the first of
/// its run is a different height, and is measured afresh.
export const heightKey = (row: Row) => (row.kind === "msg" && row.head ? `${row.key}/head` : row.key);

// The stylesheet's numbers, near enough: a line of text, and what surrounds a row.
const LINE = 21.75;
const [DAY, SYSTEM, MSG_PAD, HEAD_EXTRA, SHOW_MORE, PICTURE_EXTRA, WAITING_MIN] = [46, 36, 2, 14 + LINE, 30, 6, 84];
/// Beside the text: the avatar's column and the row's own padding.
const BESIDE_TEXT = 92;
const CHAR = 7.4;

/// How tall a row probably is, for one that has not been drawn yet. It only has to be
/// near: the row is measured as soon as it is drawn, and the view is held still while
/// the guess is put right. A picture's box is known exactly from its stated size.
export function estimate(row: Row, width: number, expanded = false): number {
  if (row.kind === "day") return DAY;
  if (row.kind === "system") return SYSTEM;
  let height = MSG_PAD + (row.head ? HEAD_EXTRA : 0);
  const { image, text } = row.m;
  if (image) {
    const box = pictureBox(image);
    height += PICTURE_EXTRA + (image.available ? box.height : Math.max(box.height, WAITING_MIN));
  }
  if (text) {
    const perLine = Math.max(8, Math.floor((Math.max(width, 240) - BESIDE_TEXT) / CHAR));
    const clean = tidy(text);
    const long = isLong(clean);
    const shown =
      long && !expanded ? clean.split("\n").slice(0, LONG_LINES).join("\n").slice(0, LONG_CHARS) : clean;
    let lines = 0;
    for (const line of shown.split("\n")) lines += Math.max(1, Math.ceil(line.length / perLine));
    height += lines * LINE + (long ? SHOW_MORE : 0);
  } else if (!image) {
    height += LINE;
  }
  return height;
}

export type Slice = {
  /// The rows to draw: from `start` up to, not including, `end`.
  start: number;
  end: number;
  /// The height of everything before them, and of everything after.
  before: number;
  after: number;
};

/// The rows that cover the stretch from `top` to `bottom` (measured from the top of the
/// first row), given every row's height. At least one row is always drawn if there is
/// one, and a stretch that lies beyond either end gets the nearest rows.
export function windowOf(heights: readonly number[], top: number, bottom: number): Slice {
  const n = heights.length;
  let total = 0;
  for (const h of heights) total += h;
  if (n === 0) return { start: 0, end: 0, before: 0, after: 0 };
  let start = 0;
  let before = 0;
  // The first row that reaches below `top`.
  while (start < n - 1 && before + heights[start] <= top) before += heights[start++];
  let end = start;
  let drawn = 0;
  do drawn += heights[end++];
  while (end < n && before + drawn < bottom);
  return { start, end, before, after: Math.max(0, total - before - drawn) };
}

/// Where row `index` begins, measured from the top of the first.
export function topOf(heights: readonly number[], index: number): number {
  let top = 0;
  for (let i = 0; i < index && i < heights.length; i++) top += heights[i];
  return top;
}

/// The row at `y` (the last one if `y` is beyond them all), and how far down it `y` is.
export function rowAt(heights: readonly number[], y: number): { index: number; into: number } | null {
  if (!heights.length) return null;
  let top = 0;
  for (let i = 0; i < heights.length; i++) {
    if (y < top + heights[i] || i === heights.length - 1) return { index: i, into: y - top };
    top += heights[i];
  }
  return null;
}

/// Whether what is drawn (`have`) still covers what is needed (`need`).
export const covers = (have: Slice, need: Slice) => have.start <= need.start && have.end >= need.end;

/// The rows to draw when the top of row `anchor` is `offset` below the top of the screen
/// (above it, if negative), the screen is `viewport` tall, and `margin` more is wanted
/// beyond it each way. With no anchor (-1) the conversation is at its end.
export function sliceAround(
  heights: readonly number[],
  anchor: number,
  offset: number,
  viewport: number,
  margin: number,
): Slice {
  const top = anchor < 0 ? topOf(heights, heights.length) - viewport : topOf(heights, anchor) - offset;
  return windowOf(heights, top - margin, top + viewport + margin);
}
