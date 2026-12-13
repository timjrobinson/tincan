// Watching a stream: asking for it, decoding what arrives, and starting over when
// decoding fails or falls behind. No React and no browser: the decoder, the transport
// and the clock are handed in.
//
// Each attempt has a number (`watch`). The moment an attempt is given up, its number
// stops being the current one, so frames and errors still on their way from it are
// ignored; they used to be fed to a closed decoder, each failure counting as another
// restart. There is at most one timer, for the next attempt, and stopping cancels it.

import { codecOf, parseFrame } from "./h264";

export type Phase = "waiting" | "playing" | "failed";

/// The part of WebCodecs' `VideoDecoder` that is used.
export type Decoder = {
  configure(config: { codec: string; optimizeForLatency: boolean }): void;
  decode(chunk: { type: "key" | "delta"; timestamp: number; data: Uint8Array }): void;
  close(): void;
  readonly decodeQueueSize: number;
};

export type PlayerDeps<F> = {
  /// Starts an attempt. Rejects if the stream cannot be had at all.
  watch(id: number, onFrame: (frame: ArrayBuffer) => void): Promise<void>;
  unwatch(id: number): void;
  /// A number for the next attempt, larger than any before.
  newId(): number;
  makeDecoder(output: (frame: F) => void, error: () => void): Decoder;
  /// Draws a decoded picture, and lets go of it.
  draw(frame: F): void;
  /// Lets go of a picture that will not be drawn.
  discard(frame: F): void;
  onPhase(phase: Phase): void;
  /// The stream cannot be had: say so and stop watching.
  onRefused(err: unknown): void;
  now(): number;
  setTimer(fn: () => void, ms: number): unknown;
  clearTimer(timer: unknown): void;
};

/// More frames than this waiting to be decoded and the screen is shown ever further
/// behind: better to start again from a fresh key frame.
const MAX_QUEUE = 30;
/// Restarts in quick succession before giving up, and what counts as quick.
const MAX_RESTARTS = 4;
const RESTART_WINDOW_MS = 30_000;
const RESTART_DELAY_MS = 300;

export function createPlayer<F>(deps: PlayerDeps<F>) {
  let live = true;
  /// The attempt whose frames count. 0: between attempts.
  let current = 0;
  let decoder: Decoder | null = null;
  let codec: string | null = null;
  let timer: unknown = null;
  let restarts = 0;
  let lastRestart = -Infinity;

  function closeDecoder() {
    try {
      decoder?.close();
    } catch {
      // Already closed by its own error.
    }
    decoder = null;
    codec = null;
  }

  function open(id: number, name: string) {
    closeDecoder();
    decoder = deps.makeDecoder(
      (frame) => {
        if (!live || id !== current) return deps.discard(frame);
        deps.draw(frame);
        deps.onPhase("playing");
      },
      () => fail(id),
    );
    decoder.configure({ codec: name, optimizeForLatency: true });
    codec = name;
  }

  function onFrame(id: number, buffer: ArrayBuffer) {
    if (!live || id !== current) return;
    const frame = parseFrame(buffer);
    if (!frame) return;
    try {
      if (frame.key) {
        // The picture's size or profile can change mid-stream; a decoder set up for the
        // old one would only fail on it.
        const name = codecOf(frame.data);
        if (name && name !== codec) open(id, name);
      }
      // Nothing can be made of what comes before the first key frame.
      if (!decoder) return;
      if (decoder.decodeQueueSize > MAX_QUEUE) return fail(id);
      decoder.decode({ type: frame.key ? "key" : "delta", timestamp: frame.timestamp, data: frame.data });
    } catch {
      fail(id);
    }
  }

  function begin() {
    const id = deps.newId();
    current = id;
    deps.watch(id, (buffer) => onFrame(id, buffer)).catch((err) => {
      if (!live || id !== current) return;
      current = 0;
      deps.onRefused(err);
    });
  }

  /// Something went wrong in attempt `id`. Ends it, and starts another unless this
  /// keeps happening.
  function fail(id: number) {
    if (!live || id !== current) return;
    current = 0;
    closeDecoder();
    deps.unwatch(id);
    const now = deps.now();
    restarts = now - lastRestart > RESTART_WINDOW_MS ? 1 : restarts + 1;
    lastRestart = now;
    if (restarts > MAX_RESTARTS) {
      deps.onPhase("failed");
      return;
    }
    deps.onPhase("waiting");
    deps.clearTimer(timer);
    timer = deps.setTimer(() => {
      timer = null;
      if (live) begin();
    }, RESTART_DELAY_MS * restarts);
  }

  begin();

  return {
    stop() {
      if (!live) return;
      live = false;
      deps.clearTimer(timer);
      timer = null;
      closeDecoder();
      if (current) deps.unwatch(current);
      current = 0;
    },
  };
}
