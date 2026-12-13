// @vitest-environment jsdom
// The list with nothing to measure (jsdom lays nothing out): it goes by its guesses, draws
// the end of a long conversation and not the rest, and keeps the rows' shapes.

import { useState } from "react";
import { afterEach, expect, test } from "vitest";
import { msg, room } from "../state/testing";
import { click, mount, named } from "../ui/testing";
import { MessageList } from "./MessageList";

const here = room("r");
let unmount = () => {};
afterEach(() => unmount());
const keys = () => Array.from(document.querySelectorAll<HTMLElement>("[data-key]")).map((r) => r.dataset.key!);
const MIN = 60_000;
const noon = new Date(2026, 4, 10, 12).getTime();

test("only the end of a long conversation is drawn, with room left for the rest", () => {
  const items = Array.from({ length: 2000 }, (_, i) => msg(i, noon + i * 10 * MIN));
  const ends: boolean[] = [];
  unmount = mount(<MessageList room={here} items={items} onOpen={() => {}} onNearTop={() => {}} onAtEnd={(e) => ends.push(e)} />);
  const drawn = keys();
  expect(drawn.length).toBeGreaterThan(10);
  expect(drawn.length).toBeLessThan(80);
  expect(drawn.at(-1)).toBe("a:1999");
  expect(drawn).not.toContain("a:0");
  // In order, without gaps.
  const numbers = drawn.filter((k) => !k.startsWith("day-")).map((k) => Number(k.slice(2)));
  expect(numbers).toEqual(numbers.map((_, i) => numbers[0] + i));
  const list = document.querySelector<HTMLElement>("[data-key]")!.parentElement!;
  expect(parseFloat(list.style.paddingTop)).toBeGreaterThan(50_000);
  expect(parseFloat(list.style.paddingBottom)).toBe(0);
});

test("a short conversation is drawn whole: day lines, runs, notices", () => {
  const items = [
    msg(1, noon),
    msg(2, noon + MIN),
    msg(3, noon + 2 * MIN, { kind: "system", text: "joined", author: "b" }),
    msg(4, noon + 24 * 60 * MIN),
  ];
  unmount = mount(
    <MessageList room={here} items={items} head={<p>start</p>} onOpen={() => {}} onNearTop={() => {}} onAtEnd={() => {}} />,
  );
  expect(keys()).toEqual(["day-a:1", "a:1", "a:2", "a:3", "day-a:4", "a:4"]);
  expect(document.body.textContent).toContain("start");
  expect(document.body.textContent).toContain("joined the chatroom");
  // The second of a run has the time in the margin instead of a name.
  const row = (key: string) => document.querySelector<HTMLElement>(`[data-key="${key}"]`)!;
  expect(row("a:1").querySelector("strong")).not.toBeNull();
  expect(row("a:2").querySelector("strong")).toBeNull();
  expect(row("a:2").querySelector("time")).not.toBeNull();
});

test("a long message that was opened out stays open as the conversation goes on", async () => {
  const long = "word ".repeat(600);
  function Page() {
    const [items, setItems] = useState([msg(1, noon, { text: long }), msg(2, noon + MIN)]);
    return (
      <>
        <button aria-label="more" onClick={() => setItems([msg(0, noon - MIN), ...items, msg(items.length + 1, noon + 9 * MIN)])} />
        <MessageList room={here} items={items} onOpen={() => {}} onNearTop={() => {}} onAtEnd={() => {}} />
      </>
    );
  }
  unmount = mount(<Page />);
  const shown = () => document.querySelector('[data-key="a:1"]')!.textContent!.length;
  expect(shown()).toBeLessThan(long.length);
  await click(named("Show more"));
  expect(shown()).toBeGreaterThan(long.length);
  // Messages arrive above and below; it is no longer the first of its run.
  await click(named("more"));
  expect(keys()).toEqual(["day-a:0", "a:0", "a:1", "a:2", "a:3"]);
  expect(shown()).toBeGreaterThan(long.length);
  await click(named("Show less"));
  expect(shown()).toBeLessThan(long.length);
});
