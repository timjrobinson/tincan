import { useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState, type ReactNode } from "react";
import type { Message, Room } from "../api/types";
import { Avatar } from "../ui/Avatar";
import { namesIn } from "../ui/format";
import { Who } from "../ui/Who";
import { Picture } from "./Picture";
import { Text } from "./Text";
import { covers, estimate, heightKey, rowAt, rowsOf, sliceAround, type Row } from "./window";
import { c } from "./classes";

const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const dayFmt = new Intl.DateTimeFormat(undefined, {
  weekday: "long",
  month: "long",
  day: "numeric",
  year: "numeric",
});

function dayLabel(ts: number) {
  const day = new Date(ts).toDateString();
  const now = new Date();
  if (day === now.toDateString()) return "Today";
  now.setDate(now.getDate() - 1);
  if (day === now.toDateString()) return "Yesterday";
  return dayFmt.format(ts);
}

/// How far beyond the screen rows are drawn, each way; and how much of that has to be
/// left before more are drawn. The gap between the two is how far one can scroll without
/// anything being drawn at all.
const [DRAWN_BEYOND, NEEDED_BEYOND] = [1000, 300];
/// This close to the end counts as being at the end, and is kept there.
const AT_END = 60;
/// This close to the top, older messages are asked for.
const NEAR_TOP = 120;
/// The screen's size before it is known (and under test, where nothing has a size).
const [GUESS_WIDTH, GUESS_HEIGHT] = [720, 900];

/// What holds the view still: the top of the row `key` is `offset` below the top of the
/// screen. No key: the view is at the end of the conversation and stays there.
type Anchor = { key: string | null; offset: number };
const END: Anchor = { key: null, offset: 0 };

/// The messages of a channel, oldest first, with a line where the day changes and each
/// person's run of messages gathered under their name, in the box that scrolls them.
///
/// Only the rows near the screen are in the page (`window.ts` has the arithmetic); the
/// others are empty space of their height, measured if they were ever drawn and guessed
/// if not. Whatever changes above what is being read (older messages arriving, a guess
/// put right, the window changing width) the row at the top of the screen stays where it
/// is, and someone at the end stays at the end. `head` is drawn above the first message.
export function MessageList({
  room,
  items,
  head,
  onOpen,
  onNearTop,
  onAtEnd,
}: {
  room: Room;
  items: Message[];
  head?: ReactNode;
  onOpen: (hash: string) => void;
  /// The top of what is loaded is on screen or close to it.
  onNearTop: () => void;
  /// The view reached the end of the conversation, or left it.
  onAtEnd: (atEnd: boolean) => void;
}) {
  const rows = useMemo(() => rowsOf(items), [items]);
  /// Heights of rows as last measured, by `heightKey`. Written when rows are measured,
  /// never while drawing.
  const [measured] = useState(() => new Map<string, number>());
  /// Long messages that have been opened out. Kept here, not in the row: a row that is
  /// scrolled away is gone, and should come back as it was left.
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  const [size, setSize] = useState({ width: 0, height: 0 });
  /// Where the view is held. It follows every scroll, which is far more often than
  /// anything needs drawing, so it is not state: `redraw` is called when different rows
  /// are needed, and drawing reads it as it then stands.
  const hold = useRef<Anchor>(END);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const scroller = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);

  const width = size.width || GUESS_WIDTH;
  const viewport = size.height || GUESS_HEIGHT;
  const heights = rows.map((row) => measured.get(heightKey(row)) ?? estimate(row, width, expanded.has(row.key)));
  const indexOf = (key: string | null) => (key === null ? -1 : rows.findIndex((row) => row.key === key));
  const slice = sliceAround(heights, indexOf(hold.current.key), hold.current.offset, viewport, DRAWN_BEYOND);

  /// What the handlers below go by. They run between renders, so they read the latest
  /// of everything here rather than what was current when they were made.
  const live = useRef({
    rows,
    heights,
    slice,
    /// Where the box was scrolled to when we last looked, to tell scrolling that has
    /// not been reported yet from the page moving under the view.
    top: 0,
    onNearTop,
    onAtEnd,
  });

  /// The row at the top of the screen and where exactly it is: from the page if a drawn
  /// row is there, from the arithmetic if the view is over empty space.
  const capture = (el: HTMLElement, box: HTMLElement): Anchor => {
    const now = live.current;
    const top = el.getBoundingClientRect().top;
    // The first row that begins on screen; failing that, the one that reaches into it.
    // What is being read is below the top edge, so a row half out of sight above it that
    // changes height should push upwards, not down into the text.
    let reaching: HTMLElement | null = null;
    for (const child of box.children as Iterable<HTMLElement>) {
      const rect = child.getBoundingClientRect();
      if (rect.bottom <= top + 1) continue;
      // Everything drawn is below the screen: nothing here to go by.
      if (rect.top - top > el.clientHeight) break;
      reaching ??= child;
      // Not a day's line: which message carries it changes as older ones arrive.
      if (rect.top < top - 0.5 || child.dataset.kind === "day") continue;
      return { key: child.dataset.key ?? null, offset: rect.top - top };
    }
    if (reaching) return { key: reaching.dataset.key ?? null, offset: reaching.getBoundingClientRect().top - top };
    const at = rowAt(now.heights, top - box.getBoundingClientRect().top);
    if (!at) return END;
    // Again not a day's line: the message under it will do as well.
    const day = now.rows[at.index].kind === "day" && at.index + 1 < now.rows.length;
    return day
      ? { key: now.rows[at.index + 1].key, offset: now.heights[at.index] - at.into }
      : { key: now.rows[at.index].key, offset: -at.into };
  };

  /// Brings the page and the bookkeeping into line. Called whenever either may have
  /// changed: after drawing, and when a row or the box changes size.
  const sync = () => {
    const el = scroller.current;
    const box = list.current;
    if (!el || !box) return;
    const now = live.current;

    let anchorRow: HTMLElement | null = null;
    for (const child of box.children as Iterable<HTMLElement>) {
      const height = child.getBoundingClientRect().height;
      if (height > 0 && child.dataset.height) measured.set(child.dataset.height, height);
      if (child.dataset.key === hold.current.key) anchorRow = child;
    }

    // Hold the view. Scrolling that happened since we last looked is the person's and
    // is kept; anything else that moved the anchor is undone.
    const scrolled = el.scrollTop - now.top;
    if (hold.current.key === null) {
      // Unless they have just scrolled away from the end, which `onScroll` is about to hear.
      if (scrolled > -AT_END) el.scrollTop = el.scrollHeight;
    } else {
      if (anchorRow) {
        const moved =
          anchorRow.getBoundingClientRect().top - el.getBoundingClientRect().top - (hold.current.offset - scrolled);
        if (Math.abs(moved) >= 0.5) el.scrollTop += moved;
      }
      // Then look again at what is at the top of the screen now. The row it was held by
      // may not be drawn, or gone, or was only the arithmetic's idea of what is there;
      // and if there was not that much to scroll by, it is not where it was.
      hold.current = capture(el, box);
    }
    now.top = el.scrollTop;

    setSize((was) =>
      was.width === el.clientWidth && was.height === el.clientHeight
        ? was
        : { width: el.clientWidth, height: el.clientHeight },
    );
    redrawIfNeeded(el);
  };

  /// Draws again if what is drawn no longer reaches far enough beyond the screen.
  const redrawIfNeeded = (el: HTMLElement) => {
    const now = live.current;
    const fresh = now.rows.map((row, i) => measured.get(heightKey(row)) ?? now.heights[i]);
    const at = hold.current.key === null ? -1 : now.rows.findIndex((row) => row.key === hold.current.key);
    const need = sliceAround(fresh, at, hold.current.offset, el.clientHeight || GUESS_HEIGHT, NEEDED_BEYOND);
    if (!covers(now.slice, need)) redraw();
  };

  const onScroll = () => {
    const el = scroller.current;
    const box = list.current;
    if (!el || !box) return;
    const now = live.current;
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < AT_END;
    hold.current = atEnd ? END : capture(el, box);
    now.top = el.scrollTop;
    now.onAtEnd(atEnd);
    if (el.scrollTop < NEAR_TOP) now.onNearTop();
    redrawIfNeeded(el);
  };

  // After every draw: the rows, their guessed heights and what was drawn are what the
  // handlers go by from here on.
  useLayoutEffect(() => {
    Object.assign(live.current, { rows, heights, slice, onNearTop, onAtEnd });
    sync();
  });

  // A row changes height by itself when its text wraps differently or a long message is
  // opened out; the box when the window is resized, a stream opens above or the draft
  // grows below.
  useEffect(() => {
    if (typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => syncLatest.current());
    if (scroller.current) watcher.observe(scroller.current);
    if (list.current) watcher.observe(list.current);
    return () => watcher.disconnect();
  }, []);
  const syncLatest = useRef(sync);
  useLayoutEffect(() => {
    syncLatest.current = sync;
  });

  const toggle = (id: string) => {
    // Hold the view by this message while it changes height: it grows and shrinks at its
    // lower end, wherever on screen it is. (At the end of the conversation, the end is
    // what stays.)
    const el = scroller.current;
    const row = Array.from((list.current?.children ?? []) as Iterable<HTMLElement>).find((r) => r.dataset.key === id);
    if (el && row && hold.current.key !== null) {
      hold.current = { key: id, offset: row.getBoundingClientRect().top - el.getBoundingClientRect().top };
    }
    setExpanded((was) => {
      const next = new Set(was);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  };

  const nameOf = namesIn(room);
  return (
    <div className={c("messages")} data-scroller ref={scroller} onScroll={onScroll}>
      <div className={c("messages-inner")}>
        {head}
        <div className={c("rows")} ref={list} style={{ paddingTop: slice.before, paddingBottom: slice.after }}>
          {rows.slice(slice.start, slice.end).map((row) => (
            <div className={c("row")} key={row.key} data-key={row.key} data-kind={row.kind} data-height={heightKey(row)}>
              <RowView
                row={row}
                room={room.id}
                name={nameOf(row.m.author)}
                expanded={expanded.has(row.key)}
                onToggle={toggle}
                onOpen={onOpen}
              />
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}

function RowView({
  row,
  room,
  name,
  expanded,
  onToggle,
  onOpen,
}: {
  row: Row;
  room: string;
  name: string;
  expanded: boolean;
  onToggle: (id: string) => void;
  onOpen: (hash: string) => void;
}) {
  const m = row.m;
  if (row.kind === "day") {
    return (
      <div className={c("day")}>
        <span>{dayLabel(m.ts)}</span>
      </div>
    );
  }
  if (row.kind === "system") {
    return (
      <div className={c("system")}>
        <Who id={m.author} name={name}>
          <strong>{name}</strong>
        </Who>{" "}
        {m.text === "joined" ? "joined the chatroom" : "was removed from the chatroom"}
        <time>{timeFmt.format(m.ts)}</time>
      </div>
    );
  }
  return (
    <div className={c(`msg${row.head ? " head" : ""}`)}>
      {row.head ? (
        <Who id={m.author} name={name}>
          <Avatar id={m.author} name={name} size={38} />
        </Who>
      ) : (
        <time className={c("gutter")}>{timeFmt.format(m.ts)}</time>
      )}
      <div className={c("body")}>
        {row.head && (
          <div className={c("meta")}>
            <Who id={m.author} name={name}>
              <strong>{name}</strong>
            </Who>
            <time>{timeFmt.format(m.ts)}</time>
          </div>
        )}
        {m.image && <Picture room={room} image={m.image} onOpen={onOpen} />}
        {m.text && <Text text={m.text} expanded={expanded} onToggle={() => onToggle(m.id)} />}
      </div>
    </div>
  );
}
