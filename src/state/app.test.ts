// The state layer driven end to end against a core whose answers arrive in an order the
// test chooses. No browser, no React.

import { expect, test } from "vitest";
import { PAGE } from "../limits";
import { harness, msg, room, settle, snapshot } from "./testing";
import { isUnread } from "./unread";

const key = "r:1";
const ids = (h: ReturnType<typeof harness>, k = key) => h.get().threads[k]?.items.map((m) => m.id);
const page = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i));

test("a message delivered while the first page loads is not lost, and read state follows what is shown", async () => {
  const h = harness();
  await h.boot();
  expect(h.waiting("get_messages").length).toBe(1);
  h.emit({ type: "message", room_id: "r", message: msg(2) });
  // Nothing has been presented yet: nothing has been read.
  expect(h.get().lastRead[key] ?? 0).toBe(0);
  await h.answer("get_messages", [msg(1)]);
  expect(ids(h)).toEqual(["a:1", "a:2"]);
  expect(h.get().latest[key]).toBe(2);
  expect(h.get().lastRead[key]).toBe(2);
});

test("a failed first page is an error to retry, not an empty channel", async () => {
  const h = harness();
  await h.boot();
  await h.fail("get_messages", "offline");
  expect(h.get().threads[key]).toMatchObject({ loaded: false, more: true, loading: false, error: "offline" });
  // A background event for the chatroom does not hammer a core that is failing.
  h.emit({ type: "room", room: room("r") });
  expect(h.waiting("get_messages").length).toBe(0);
  // Opening the chatroom again asks again.
  h.app.selectRoom("r");
  expect(h.waiting("get_messages").length).toBe(1);
  expect(h.waiting("get_messages")[0].args.before).toBeNull();
  await h.answer("get_messages", [msg(1)]);
  expect(h.get().threads[key]).toMatchObject({ loaded: true, more: false, error: null });
  expect(ids(h)).toEqual(["a:1"]);
});

test("a failed older page keeps its place", async () => {
  const h = harness();
  await h.boot();
  await h.answer("get_messages", page(101, 180));
  void h.app.loadOlder();
  await h.fail("get_messages");
  expect(h.get().threads[key]).toMatchObject({ loaded: true, more: true, error: "it broke" });
  void h.app.loadOlder();
  expect(h.waiting("get_messages")[0].args.before).toEqual({ ts: 101, id: "a:101" });
});

test("a late old message does not become the paging cursor", async () => {
  const h = harness();
  await h.boot();
  await h.answer("get_messages", page(101, 180));
  h.emit({ type: "message", room_id: "r", message: msg(12) });
  expect(ids(h)![0]).toBe("a:12");
  void h.app.loadOlder();
  expect(h.waiting("get_messages")[0].args).toMatchObject({ before: { ts: 101, id: "a:101" }, limit: PAGE });
  await h.answer("get_messages", page(21, 100));
  expect(ids(h)!.length).toBe(161);
  expect(ids(h)!.slice(0, 3)).toEqual(["a:12", "a:21", "a:22"]);
});

test("a page still on its way when everything is refreshed is dropped", async () => {
  const h = harness();
  await h.boot();
  // The first page is held. A resync arrives; its snapshot and new first page complete.
  h.emit({ type: "resync" });
  await settle();
  await h.answer("get_state", snapshot());
  expect(h.waiting("get_messages").length).toBe(2);
  const [old, fresh] = h.waiting("get_messages");
  fresh.resolve([]);
  await settle();
  expect(h.get().threads[key]).toMatchObject({ loaded: true, more: false });
  // Now the page from before the refresh comes back: the message it holds was deleted.
  old.resolve([msg(1)]);
  await settle();
  expect(ids(h)).toEqual([]);
});

test("refreshing twice in a row leaves one consistent state", async () => {
  const h = harness();
  await h.boot();
  await h.answer("get_messages", [msg(1)]);
  h.emit({ type: "resync" });
  h.emit({ type: "resync" });
  h.emit({ type: "resync" });
  await settle();
  // One snapshot at a time, and one more for everything asked meanwhile: not three.
  expect(h.waiting("get_state").length).toBe(1);
  await h.answer("get_state", snapshot());
  expect(h.waiting("get_state").length).toBe(1);
  await h.answer("get_state", snapshot());
  expect(h.waiting("get_state").length).toBe(0);
  // Each snapshot asked for the open channel again; only the last request still counts.
  const [stale, fresh] = h.waiting("get_messages");
  stale.resolve([msg(99)]);
  fresh.resolve([msg(1), msg(2)]);
  await settle();
  expect(ids(h)).toEqual(["a:1", "a:2"]);
  expect(h.get().ready).toBe(true);
});

test("events that arrive while a snapshot is fetched are applied after it, in order", async () => {
  const h = harness();
  void h.app.start();
  await settle();
  // Subscribed, snapshot not back yet: a chatroom is renamed and a message arrives.
  h.emit({ type: "room", room: room("r", [[1]], { name: "Renamed" }) });
  h.emit({ type: "message", room_id: "r", message: msg(7) });
  expect(h.get().rooms.r).toBeUndefined();
  await h.answer("get_state", snapshot([room("r", [[1, 5]])]));
  expect(h.get().rooms.r.name).toBe("Renamed");
  expect(h.get().latest[key]).toBe(7);
  await h.answer("get_messages", [msg(5)]);
  expect(ids(h)).toEqual(["a:5", "a:7"]);
});

test("a chatroom that goes away takes its state and its pending pages with it", async () => {
  const h = harness();
  await h.boot(snapshot([room("r"), room("s")]));
  h.app.selectChannel("r", 1);
  expect(h.waiting("get_messages").length).toBe(1);
  h.emit({ type: "message", room_id: "r", message: msg(3) });
  h.app.watchStream("r", "dev2");
  h.emit({ type: "room_removed", room_id: "r" });
  expect(h.get().roomId).toBe("s");
  const [gone] = h.waiting("get_messages").filter((c) => c.args.room === "r");
  gone.resolve([msg(1)]);
  await settle();
  const s = h.get();
  expect(Object.keys(s.threads).filter((k) => k.startsWith("r:"))).toEqual([]);
  expect(Object.keys(s.latest).filter((k) => k.startsWith("r:"))).toEqual([]);
  expect(Object.keys(s.lastRead).filter((k) => k.startsWith("r:"))).toEqual([]);
  expect(s.channelByRoom.r).toBeUndefined();
  expect(s.watching).toBeNull();
  expect(JSON.parse(h.stored.get("tincan.channels")!)).toEqual({});
});

test("a chatroom whose ID begins like another's is not swept away with it", async () => {
  const h = harness();
  await h.boot(snapshot([room("r"), room("r2")]));
  await h.answer("get_messages", [msg(1)]);
  h.app.selectRoom("r2");
  await h.answer("get_messages", [msg(2)]);
  h.emit({ type: "room_removed", room_id: "r" });
  expect(Object.keys(h.get().threads)).toEqual(["r2:1"]);
});

test("unread comes from the snapshot, with no extra queries", async () => {
  const h = harness({ stored: { "tincan.lastRead": JSON.stringify({ "r:1": 10, "r:2": 10 }) } });
  await h.boot(snapshot([room("r", [[1, 10], [2, 30]])]));
  expect(h.waiting("get_messages").length).toBe(1);
  expect(isUnread(h.get(), "r", 1)).toBe(false);
  expect(isUnread(h.get(), "r", 2)).toBe(true);
});

test("a message is read only if it is in view", async () => {
  const h = harness();
  await h.boot();
  await h.answer("get_messages", [msg(1)]);
  expect(isUnread(h.get(), "r", 1)).toBe(false);
  // The window does not have the keyboard.
  h.world.focused = false;
  h.emit({ type: "message", room_id: "r", message: msg(2) });
  expect(isUnread(h.get(), "r", 1)).toBe(true);
  h.world.focused = true;
  h.app.setAtBottom(false);
  h.app.setAtBottom(true);
  expect(isUnread(h.get(), "r", 1)).toBe(false);
  // Scrolled up into older messages.
  h.app.setAtBottom(false);
  h.emit({ type: "message", room_id: "r", message: msg(3) });
  expect(isUnread(h.get(), "r", 1)).toBe(true);
  h.app.setAtBottom(true);
  expect(isUnread(h.get(), "r", 1)).toBe(false);
});

test("a message dated before what was read still shows as unread when it arrives unseen", async () => {
  const h = harness({ stored: { "tincan.lastRead": JSON.stringify({ "r:2": 100 }) } });
  await h.boot(snapshot([room("r", [[1], [2, 100]])]));
  expect(isUnread(h.get(), "r", 2)).toBe(false);
  h.emit({ type: "message", room_id: "r", message: msg(9, 40, { channel: 2 }) });
  expect(isUnread(h.get(), "r", 2)).toBe(true);
  // Our own message from another device does not.
  h.emit({ type: "message", room_id: "r", message: msg(10, 41, { channel: 2, author: "me" }) });
  expect(isUnread(h.get(), "r", 2)).toBe(false);
});

test("threads nobody is looking at are cut back, and only a few are kept", async () => {
  const channels: [number][] = Array.from({ length: 12 }, (_, i) => [i + 1]);
  const h = harness();
  await h.boot(snapshot([room("r", channels)]));
  await h.answer("get_messages", page(1, 80));
  void h.app.loadOlder();
  await h.answer("get_messages", page(-79, 0));
  expect(ids(h)!.length).toBe(160);
  for (let c = 2; c <= 12; c++) {
    h.app.selectChannel("r", c);
    await h.answer("get_messages", []);
  }
  expect(Object.keys(h.get().threads).length).toBeLessThanOrEqual(9);
  expect(h.get().threads[key]).toBeUndefined();
  // Coming back loads it afresh.
  h.app.selectChannel("r", 1);
  expect(h.waiting("get_messages")[0].args.before).toBeNull();
  await h.answer("get_messages", page(1, 80));
  h.app.selectChannel("r", 2);
  await settle();
  expect(ids(h)!.length).toBe(80);
});

test("settings: an older snapshot never replaces a newer one", async () => {
  const h = harness();
  await h.boot();
  const s = (rev: number, volumes: Record<string, number>) => ({ ...h.get().settings, rev, volumes });
  // Two changes to two people, answered in reverse order, with events in between.
  const a = h.app.setVolume("alice", 50);
  const b = h.app.setVolume("bob", 150);
  expect(h.waiting("set_volume").map((c) => c.args)).toEqual([
    { person: "alice", volume: 50 },
    { person: "bob", volume: 150 },
  ]);
  const [first, second] = h.waiting("set_volume");
  h.emit({ type: "settings", settings: s(2, { alice: 50, bob: 150 }) });
  second.resolve(s(2, { alice: 50, bob: 150 }));
  first.resolve(s(1, { alice: 50 }));
  await Promise.all([a, b]);
  expect(h.get().settings.volumes).toEqual({ alice: 50, bob: 150 });
});

test("settings: a refused write is reported and changes nothing", async () => {
  const h = harness();
  await h.boot();
  const done = h.app.setIgnored("mallory", true);
  await h.fail("set_ignored", "disk full");
  expect(await done).toBe(false);
  expect(h.get().settings.ignored).toEqual([]);
  expect(h.get().toasts.map((t) => t.text)).toEqual(["disk full"]);
  // Toasts go away by themselves.
  h.timers.forEach((fn) => fn());
  expect(h.get().toasts).toEqual([]);
});

test("the end of a stream only counts for the attempt that is running", async () => {
  const h = harness();
  await h.boot();
  h.app.watchStream("r", "dev2");
  const first = h.app.newWatch();
  const second = h.app.newWatch();
  expect(second).toBeGreaterThan(first);
  h.emit({ type: "stream_ended", device: "dev2", watch: first });
  expect(h.get().watching).toEqual({ room: "r", device: "dev2" });
  h.emit({ type: "stream_ended", device: "dev2", watch: second });
  expect(h.get().watching).toBeNull();
});

test("a link code is done when the core says that code was used", async () => {
  const h = harness();
  await h.boot();
  h.emit({ type: "profile", me: { id: "me", device: "dev", name: "Me", devices: 2 } });
  expect(h.get().linked).toEqual({});
  h.emit({ type: "link_done", code: "abc" });
  expect(h.get().linked).toEqual({ abc: true });
});

test("a picture that arrives is shown wherever it was waiting; one that is gone can be asked for", async () => {
  const h = harness();
  await h.boot();
  const image = { hash: "h", width: 4, height: 3, size: 9, available: false, held: false, thumb: null };
  await h.answer("get_messages", [msg(1, 1, { image })]);
  h.emit({ type: "image", room_id: "r", hash: "h" });
  expect(h.get().threads[key].items[0].image).toMatchObject({ available: true, held: false });
  h.app.imageGone("r", "h");
  expect(h.get().threads[key].items[0].image).toMatchObject({ available: false, held: true });
  const asked = h.app.fetchImage("r", "h");
  expect(h.get().threads[key].items[0].image).toMatchObject({ available: false, held: false });
  await h.fail("fetch_image");
  await asked;
  expect(h.get().threads[key].items[0].image).toMatchObject({ held: true });
});

test("storage that holds rubbish, or cannot be written, does not stop the app", async () => {
  const h = harness({ stored: { "tincan.channels": "{not json", "tincan.lastRead": '{"r:1":"yesterday"}' } });
  expect(h.get().channelByRoom).toEqual({});
  expect(h.get().lastRead).toEqual({});
  await h.boot();
  await h.answer("get_messages", [msg(1)]);
  expect(h.get().lastRead[key]).toBe(1);
});

test("a core that cannot be reached at start is reported", async () => {
  const h = harness();
  void h.app.start();
  await settle();
  await h.fail("get_state", "no core");
  expect(h.get()).toMatchObject({ ready: false, failed: "no core" });
});

// Showing a screen.

const inVoice = (more: object = {}) => ({ room: "r", channel: 2, muted: false, stream: null, viewers: [], ...more });
const game = (title: string, source = "x11:A") => ({ title, source });

function streaming() {
  const h = harness();
  const starts: [string | undefined, string | undefined][] = [];
  const info = { supported: true, sources: [], game: null as ReturnType<typeof game> | null, encoding: null as string | null };
  h.shell.streamInfo = async () => ({ ...info });
  h.shell.streamStart = async (source, title) => {
    starts.push([source, title]);
    h.emit({ type: "my_voice", voice: inVoice({ stream: title ?? "Screen" }) });
  };
  return { h, starts, info };
}

test("the encoder is asked about when someone starts watching, and forgotten with the stream", async () => {
  const { h, info } = streaming();
  await h.boot();
  h.emit({ type: "my_voice", voice: inVoice({ stream: "Screen" }) });
  await settle();
  expect(h.get().screens.encoding ?? null).toBeNull();
  info.encoding = "software (no graphics card encoder)";
  h.emit({ type: "my_voice", voice: inVoice({ stream: "Screen", viewers: ["bob"] }) });
  await settle();
  expect(h.get().screens.encoding).toBe("software (no graphics card encoder)");
  h.emit({ type: "my_voice", voice: inVoice() });
  expect(h.get().screens.encoding).toBeNull();
});

test("an encoder that had not started yet is asked about once more", async () => {
  const { h, info } = streaming();
  await h.boot();
  h.emit({ type: "my_voice", voice: inVoice({ stream: "Screen", viewers: ["bob"] }) });
  await settle();
  expect(h.get().screens.encoding ?? null).toBeNull();
  info.encoding = "the graphics card (NVENC)";
  h.timers.splice(0).forEach((fn) => fn());
  await settle();
  expect(h.get().screens.encoding).toBe("the graphics card (NVENC)");
});

test("a game noticed while the screens were being asked about is not replaced by the older answer", async () => {
  const { h } = streaming();
  await h.boot();
  let answer: (v: { supported: boolean; sources: []; game: null }) => void = () => {};
  h.shell.streamInfo = () => new Promise((resolve) => (answer = resolve));
  h.emit({ type: "my_voice", voice: inVoice() });
  h.emit({ type: "game", game: game("Tetris") });
  answer({ supported: true, sources: [], game: null });
  await settle();
  expect(h.get().screens).toMatchObject({ supported: true, game: game("Tetris") });
  // Out of voice nothing looks for games, so the offer goes with it.
  h.emit({ type: "my_voice", voice: null });
  expect(h.get().screens.game).toBeNull();
});

test("the offer shows the game as it is when pressed", async () => {
  const { h, starts } = streaming();
  await h.boot();
  h.emit({ type: "my_voice", voice: inVoice() });
  await settle();
  h.emit({ type: "game", game: game("Tetris") });
  h.emit({ type: "game", game: game("Doom", "x11:B") });
  await h.app.showGame();
  expect(starts).toEqual([["x11:B", "Doom"]]);
  h.emit({ type: "game", game: null });
  starts.length = 0;
  h.emit({ type: "my_voice", voice: inVoice() });
  await h.app.showGame();
  expect(starts).toEqual([]);
});

test("a stream named after a game stops carrying the name when the game is gone", async () => {
  const { h, starts } = streaming();
  await h.boot();
  h.emit({ type: "my_voice", voice: inVoice() });
  await settle();
  h.emit({ type: "game", game: game("Tetris") });
  await h.app.showGame();
  // Someone watching does not keep the name of a game that is not there.
  h.emit({ type: "my_voice", voice: inVoice({ stream: "Tetris", viewers: ["bob"] }) });
  h.emit({ type: "game", game: null });
  await settle();
  expect(starts).toEqual([["x11:A", "Tetris"], ["x11:A", undefined]]);
  expect(h.get().voice?.stream).toBe("Screen");
  // Once is enough: it is a plain screen from here on, whatever turns up.
  h.emit({ type: "game", game: game("Doom") });
  h.emit({ type: "game", game: null });
  await settle();
  expect(starts.length).toBe(2);
});

test("a game whose window is renamed renames the stream only while nobody watches, and not all the time", async () => {
  const { h, starts } = streaming();
  await h.boot();
  h.emit({ type: "my_voice", voice: inVoice() });
  await settle();
  h.emit({ type: "game", game: game("Tetris") });
  await h.app.showGame();
  h.emit({ type: "my_voice", voice: inVoice({ stream: "Tetris", viewers: ["bob"] }) });
  h.emit({ type: "game", game: game("Tetris - level 2") });
  await settle();
  expect(starts.length).toBe(1);
  // The last viewer leaves: now it costs nobody anything.
  h.emit({ type: "my_voice", voice: inVoice({ stream: "Tetris" }) });
  await settle();
  expect(starts.at(-1)).toEqual(["x11:A", "Tetris - level 2"]);
  expect(starts.length).toBe(2);
  // A title that keeps changing is followed at intervals, not every time.
  h.timers.length = 0;
  h.emit({ type: "game", game: game("Tetris - 59 fps") });
  h.emit({ type: "game", game: game("Tetris - 60 fps") });
  await settle();
  expect(starts.length).toBe(2);
  expect(h.timers.length).toBe(1);
  h.world.now += 60_000;
  h.timers.splice(0).forEach((fn) => fn());
  await settle();
  expect(starts.at(-1)).toEqual(["x11:A", "Tetris - 60 fps"]);
  expect(starts.length).toBe(3);
});

test("a screen picked by hand is never renamed after a game", async () => {
  const { h, starts } = streaming();
  await h.boot();
  h.emit({ type: "my_voice", voice: inVoice() });
  await settle();
  await h.app.showScreen("x11:A");
  h.emit({ type: "game", game: game("Tetris") });
  h.emit({ type: "game", game: null });
  await settle();
  expect(starts).toEqual([["x11:A", undefined]]);
});
