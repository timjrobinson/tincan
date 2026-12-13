// @vitest-environment jsdom
// A picture opened large from the conversation: it opens, the keyboard closes it, and
// focus goes back to where the person was.

import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { app } from "../state";
import { msg, room } from "../state/testing";
import { $, click, mount, named, press, settled } from "../ui/testing";
import { Chat } from "./Chat";

const core = vi.hoisted(() => ({ fail: false }));

vi.mock("../api/core", async (original) => {
  const real = await original<typeof import("../api/core")>();
  return {
    ...real,
    invoke: async (cmd: string) => {
      if (cmd !== "get_image") return null;
      if (core.fail) throw new real.ApiError("unreadable", "error");
      return { mime: "image/png", data: btoa("picture") };
    },
  };
});

const here = room("r");
const image = (hash: string) => ({ hash, width: 40, height: 30, size: 7, available: true, held: false, thumb: null });
let unmount = () => {};

beforeEach(async () => {
  core.fail = false;
  const items = [msg(1), msg(2, 2, { text: "", image: image("h1") }), msg(3, 3, { image: image("h2") })];
  const thread = { items, loaded: true, more: false, loading: false, error: null, cursor: null };
  app.store.set({ rooms: { r: here }, roomId: "r", channelByRoom: { r: 1 }, threads: { "r:1": thread } });
  unmount = mount(<Chat room={here} />);
  await settled();
});
afterEach(() => unmount());

const thumbs = () => Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label="View image"]'));
const box = () => $('[role="dialog"][aria-label="Image"]');

test("a picture opens large, Escape closes it, and focus returns to the picture", async () => {
  expect(thumbs().length).toBe(2);
  expect(box()).toBeNull();
  thumbs()[1].focus();
  await click(thumbs()[1]);
  await settled();
  expect(box()).not.toBeNull();
  expect(box().getAttribute("aria-modal")).toBe("true");
  expect(box().querySelector("img")?.getAttribute("src")).toBe(thumbs()[1].querySelector("img")?.getAttribute("src"));
  // Focus is inside it, so the keyboard reaches it.
  expect(box().contains(document.activeElement)).toBe(true);

  await press("Escape");
  expect(box()).toBeNull();
  expect(document.activeElement).toBe(thumbs()[1]);
});

test("its button and a click on it close it too, and Tab does not leave it", async () => {
  thumbs()[0].focus();
  await click(thumbs()[0]);
  await settled();
  // Backwards from the picture itself goes to its last button, and forwards from there
  // comes round again instead of out into the conversation.
  await press("Tab", { shiftKey: true });
  expect(document.activeElement).toBe(named("Close"));
  await press("Tab");
  expect(box().contains(document.activeElement)).toBe(true);
  await click(named("Close"));
  expect(box()).toBeNull();
  expect(document.activeElement).toBe(thumbs()[0]);

  await click(thumbs()[0]);
  await click(box());
  expect(box()).toBeNull();
});

test("a picture that cannot be read says so and can still be closed", async () => {
  core.fail = true;
  const { Lightbox } = await import("./Lightbox");
  unmount();
  let closed = 0;
  unmount = mount(<Lightbox room="r" hash="gone" onClose={() => closed++} />);
  await settled();
  expect(box().textContent).toContain("This image could not be shown");
  await press("Escape");
  expect(closed).toBe(1);
});
