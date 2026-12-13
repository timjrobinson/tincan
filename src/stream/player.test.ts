import { expect, test } from "vitest";
import { createPlayer, type Decoder, type Phase } from "./player";

const SPS = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2a, 0xac, 0x2b];
const SPS_SMALL = [0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0xac, 0x2b];

function frame(key: boolean, body: number[] = [0, 0, 0, 1, 0x41, 1]) {
  const bytes = new Uint8Array(9 + body.length);
  bytes[0] = key ? 1 : 0;
  bytes.set(body, 9);
  return bytes.buffer;
}

function setup() {
  const world = {
    now: 0,
    watches: [] as { id: number; send: (f: ArrayBuffer) => void; refuse: (e: unknown) => void }[],
    unwatched: [] as number[],
    decoders: [] as { codec: string; decoded: number; closed: boolean; queue: number; fail(): void; out(f: string): void }[],
    timers: [] as { fn: () => void; ms: number; live: boolean }[],
    phases: [] as Phase[],
    drawn: [] as string[],
    discarded: [] as string[],
    refused: [] as unknown[],
    throwOnDecode: false,
  };
  let nextId = 100;
  const player = createPlayer<string>({
    watch(id, onFrame) {
      return new Promise<void>((_, reject) => world.watches.push({ id, send: onFrame, refuse: reject }));
    },
    unwatch: (id) => void world.unwatched.push(id),
    newId: () => ++nextId,
    makeDecoder(output, error) {
      const d = { codec: "", decoded: 0, closed: false, queue: 0, fail: error, out: output };
      world.decoders.push(d);
      const decoder: Decoder = {
        configure: (c) => void (d.codec = c.codec),
        decode() {
          if (d.closed) throw new Error("closed");
          if (world.throwOnDecode) throw new Error("bad frame");
          d.decoded++;
        },
        close() {
          if (d.closed) throw new Error("already closed");
          d.closed = true;
        },
        get decodeQueueSize() {
          return d.queue;
        },
      };
      return decoder;
    },
    draw: (f) => void world.drawn.push(f),
    discard: (f) => void world.discarded.push(f),
    onPhase: (p) => void world.phases.push(p),
    onRefused: (e) => void world.refused.push(e),
    now: () => world.now,
    setTimer(fn, ms) {
      const t = { fn, ms, live: true };
      world.timers.push(t);
      return t;
    },
    clearTimer(t) {
      if (t) (t as { live: boolean }).live = false;
    },
  });
  const fire = () => {
    const due = world.timers.filter((t) => t.live);
    due.forEach((t) => {
      t.live = false;
      t.fn();
    });
    return due.length;
  };
  return { world, player, fire };
}

test("nothing is decoded before the first key frame, then everything is", () => {
  const { world } = setup();
  const [w] = world.watches;
  w.send(frame(false));
  expect(world.decoders.length).toBe(0);
  w.send(frame(true, SPS));
  w.send(frame(false));
  expect(world.decoders[0]).toMatchObject({ codec: "avc1.64002a", decoded: 2 });
  world.decoders[0].out("picture");
  expect(world.drawn).toEqual(["picture"]);
  expect(world.phases.at(-1)).toBe("playing");
});

test("one decode failure is one restart, however many frames follow it", () => {
  const { world, fire } = setup();
  const [w] = world.watches;
  w.send(frame(true, SPS));
  world.throwOnDecode = true;
  w.send(frame(false));
  world.throwOnDecode = false;
  // Frames still arriving from the attempt that was just given up.
  for (let i = 0; i < 50; i++) w.send(frame(false));
  world.decoders[0].fail();
  expect(world.unwatched).toEqual([101]);
  expect(world.timers.filter((t) => t.live).length).toBe(1);
  expect(world.phases.at(-1)).toBe("waiting");
  expect(fire()).toBe(1);
  expect(world.watches.map((x) => x.id)).toEqual([101, 102]);
  // The old attempt is still ignored; the new one plays.
  w.send(frame(true, SPS));
  expect(world.decoders.length).toBe(1);
  world.watches[1].send(frame(true, SPS));
  expect(world.decoders.length).toBe(2);
  expect(world.decoders[1].decoded).toBe(1);
});

test("falling behind starts over from a key frame", () => {
  const { world, fire } = setup();
  world.watches[0].send(frame(true, SPS));
  world.decoders[0].queue = 31;
  world.watches[0].send(frame(false));
  expect(world.decoders[0].closed).toBe(true);
  expect(world.unwatched).toEqual([101]);
  fire();
  expect(world.watches.length).toBe(2);
});

test("gives up after repeated failures, and stays given up", () => {
  const { world, fire } = setup();
  for (let i = 0; i < 4; i++) {
    world.watches.at(-1)!.send(frame(true, SPS));
    world.decoders.at(-1)!.fail();
    expect(fire()).toBe(1);
  }
  world.watches.at(-1)!.send(frame(true, SPS));
  world.decoders.at(-1)!.fail();
  expect(world.phases.at(-1)).toBe("failed");
  expect(world.unwatched.length).toBe(5);
  // No timer left to start it again behind the person's back.
  expect(fire()).toBe(0);
  expect(world.watches.length).toBe(5);
});

test("failures far apart do not add up", () => {
  const { world, fire } = setup();
  for (let i = 0; i < 10; i++) {
    world.now += 60_000;
    world.watches.at(-1)!.send(frame(true, SPS));
    world.decoders.at(-1)!.fail();
    expect(fire()).toBe(1);
  }
  expect(world.phases).not.toContain("failed");
});

test("a change of picture size mid-stream sets up a new decoder", () => {
  const { world } = setup();
  const [w] = world.watches;
  w.send(frame(true, SPS));
  w.send(frame(true, SPS));
  expect(world.decoders.length).toBe(1);
  w.send(frame(true, SPS_SMALL));
  expect(world.decoders.length).toBe(2);
  expect(world.decoders[0].closed).toBe(true);
  expect(world.decoders[1]).toMatchObject({ codec: "avc1.42001f", decoded: 1 });
  expect(world.unwatched).toEqual([]);
});

test("stopping cancels the pending restart and ignores everything after", () => {
  const { world, player, fire } = setup();
  world.watches[0].send(frame(true, SPS));
  world.decoders[0].fail();
  player.stop();
  expect(fire()).toBe(0);
  expect(world.watches.length).toBe(1);
  // Stopping while playing unwatches that attempt, once.
  const second = setup();
  second.world.watches[0].send(frame(true, SPS));
  second.player.stop();
  second.player.stop();
  expect(second.world.unwatched).toEqual([101]);
  expect(second.world.decoders[0].closed).toBe(true);
  second.world.watches[0].send(frame(true, SPS));
  second.world.decoders[0].out("late");
  expect(second.world.drawn).toEqual([]);
  expect(second.world.discarded).toEqual(["late"]);
});

test("mounting, unmounting and mounting again leaves one watch running", () => {
  // What React's StrictMode does to the component that owns a player.
  const first = setup();
  first.player.stop();
  expect(first.world.unwatched).toEqual([101]);
  const again = setup();
  expect(again.world.watches.length).toBe(1);
  expect(again.world.unwatched).toEqual([]);
});

test("a stream that cannot be had is reported once, not retried", async () => {
  const { world, fire } = setup();
  world.watches[0].refuse(new Error("not in that channel"));
  await Promise.resolve();
  await Promise.resolve();
  expect(world.refused.length).toBe(1);
  expect(fire()).toBe(0);
  // After stopping, a refusal is nobody's business.
  const second = setup();
  second.player.stop();
  second.world.watches[0].refuse(new Error("late"));
  await Promise.resolve();
  await Promise.resolve();
  expect(second.world.refused).toEqual([]);
});
