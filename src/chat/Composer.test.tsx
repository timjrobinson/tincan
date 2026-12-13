// @vitest-environment jsdom
// Writing and sending a message, in the conversation it belongs to: what goes to the
// core, what stays in the field when it does not go, and pictures handed over by a drop.

import { act } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ApiError } from "../api/core";
import { MAX_TEXT_LEN } from "../limits";
import { app } from "../state";
import { msg, room } from "../state/testing";
import { $, click, mount, named, press, settled, type } from "../ui/testing";
import { Chat } from "./Chat";

type Sent = { cmd: string; args: Record<string, unknown>; finish(ok: boolean): void };
const world = vi.hoisted(() => ({ sent: [] as Sent[], toasts: [] as string[], prepared: [] as Blob[] }));

vi.mock("../state", async (original) => ({
  ...(await original<typeof import("../state")>()),
  toast: (text: string) => void world.toasts.push(text),
  /// Every command waits to be told how it went.
  run: (cmd: string, args: Record<string, unknown>) =>
    new Promise((resolve) => {
      world.sent.push({
        cmd,
        args,
        finish: (ok) => resolve(ok ? { ok, value: null } : { ok, error: new Error("refused") as ApiError }),
      });
    }),
}));

vi.mock("./prepare", () => ({
  prepareImage: async (file: Blob) => {
    world.prepared.push(file);
    const n = world.prepared.length;
    return { data: `data${n}`, width: 4, height: 3, preview: `blob:preview${n}`, thumb: `thumb${n}` };
  },
}));

const here = room("r", [[1], [2]]);
let unmount = () => {};

beforeEach(() => {
  world.sent = [];
  world.toasts = [];
  world.prepared = [];
  const thread = { items: [msg(1)], loaded: true, more: false, loading: false, error: null, cursor: null };
  app.store.set({ rooms: { r: here }, roomId: "r", channelByRoom: { r: 1 }, threads: { "r:1": thread, "r:2": thread } });
  unmount = mount(<Chat room={here} />);
});
afterEach(() => unmount());

const field = () => named<HTMLTextAreaElement>("Message #c1");
const pictures = () => Array.from(document.querySelectorAll<HTMLImageElement>('img[src^="blob:preview"]'));
const finish = async (ok: boolean) => {
  await act(async () => world.sent.at(-1)!.finish(ok));
  await settled();
};
const png = (name: string) => new File(["x"], name, { type: "image/png" });

/// Lets go of files over `target`, as the window reports it.
async function drop(target: Element, files: File[]) {
  const event = new Event("drop", { bubbles: true, cancelable: true });
  Object.assign(event, { dataTransfer: { files, types: ["Files"] } });
  await act(async () => void target.dispatchEvent(event));
  await settled();
  return event;
}

test("Enter sends what was written, trimmed, to the channel on screen, and empties the field", async () => {
  expect(named<HTMLButtonElement>("Send").disabled).toBe(true);
  await type(field(), "  hello there \n");
  field().focus();
  // Shift+Enter is a new line, not a send.
  await press("Enter", { shiftKey: true });
  expect(world.sent).toEqual([]);
  await press("Enter");
  expect(world.sent.map(({ cmd, args }) => ({ cmd, args }))).toEqual([
    { cmd: "send_message", args: { room: "r", channel: 1, text: "hello there" } },
  ]);
  expect(field().value).toBe("");
  await finish(true);
  expect(field().value).toBe("");

  // The button does the same, and nothing but spaces is nothing to send.
  await type(field(), "   ");
  expect(named<HTMLButtonElement>("Send").disabled).toBe(true);
  await type(field(), "again");
  await click(named("Send"));
  expect(world.sent.length).toBe(2);
  expect(world.sent[1].args.text).toBe("again");
});

test("text is cut at the limit by characters, so an emoji counts once", async () => {
  await type(field(), "😀".repeat(MAX_TEXT_LEN + 5));
  expect(Array.from(field().value).length).toBe(MAX_TEXT_LEN);
  expect(field().value.length).toBe(MAX_TEXT_LEN * 2);
  await type(field(), "a".repeat(MAX_TEXT_LEN + 5));
  expect(field().value.length).toBe(MAX_TEXT_LEN);
  // Under the limit nothing is touched.
  await type(field(), "a😀b");
  expect(field().value).toBe("a😀b");
});

test("a message that did not go is put back, ahead of what was typed since", async () => {
  await type(field(), "first try");
  field().focus();
  await press("Enter");
  expect(field().value).toBe("");
  await type(field(), "meanwhile");
  await finish(false);
  expect(field().value).toBe("first try\nmeanwhile");
  // And it can be sent again as it stands.
  await press("Enter");
  expect(world.sent.at(-1)!.args.text).toBe("first try\nmeanwhile");
  await finish(true);
  expect(field().value).toBe("");
});

test("a dropped picture is attached exactly once, wherever in the conversation it lands", async () => {
  // On the field itself: it is inside the conversation, which is what takes drops.
  const event = await drop(field(), [png("a.png")]);
  expect(event.defaultPrevented).toBe(true);
  expect(world.prepared.length).toBe(1);
  expect(pictures().length).toBe(1);
  // On the messages.
  await drop($('[role="log"], main'), [png("b.png")]);
  expect(world.prepared.length).toBe(2);
  expect(pictures().length).toBe(2);
  // Something that is not a picture is said, not attached.
  await drop(field(), [new File(["x"], "notes.txt", { type: "text/plain" })]);
  expect(pictures().length).toBe(2);
  expect(world.toasts).toEqual(["Only images can be sent for now"]);
  // The field now asks for a caption.
  expect($("textarea").getAttribute("placeholder")).toBe("Add a caption");
});

test("pictures go one at a time with the words on the first; what fails stays attached with its words", async () => {
  await drop(field(), [png("a.png"), png("b.png")]);
  expect(pictures().length).toBe(2);
  await type($<HTMLTextAreaElement>("textarea"), "look");
  await click(named("Send"));
  expect(world.sent.length).toBe(1);
  expect(world.sent[0]).toMatchObject({
    cmd: "send_image",
    args: { room: "r", channel: 1, data: "data1", width: 4, height: 3, thumb: "thumb1", text: "look" },
  });
  // Nothing else goes meanwhile.
  expect(named<HTMLButtonElement>("Send").disabled).toBe(true);
  await press("Enter");
  expect(world.sent.length).toBe(1);

  await finish(true);
  expect(pictures().length).toBe(1);
  expect(world.sent.length).toBe(2);
  expect(world.sent[1].args).toMatchObject({ data: "data2", text: "" });
  await finish(false);
  // The second is still there to try again; the words went with the first.
  expect(pictures().map((p) => p.getAttribute("src"))).toEqual(["blob:preview2"]);
  expect($<HTMLTextAreaElement>("textarea").value).toBe("");
  expect(named<HTMLButtonElement>("Send").disabled).toBe(false);
});

test("when the first picture fails its words come back too", async () => {
  await drop(field(), [png("a.png")]);
  await type($<HTMLTextAreaElement>("textarea"), "look");
  await click(named("Send"));
  await finish(false);
  expect(pictures().length).toBe(1);
  expect($<HTMLTextAreaElement>("textarea").value).toBe("look");
});

test("a draft belongs to its channel", async () => {
  await type(field(), "for channel one");
  await drop(field(), [png("a.png")]);
  await act(async () => app.store.set({ channelByRoom: { r: 2 } }));
  expect(named<HTMLTextAreaElement>("Message #c2").value).toBe("");
  expect(pictures().length).toBe(0);
});
