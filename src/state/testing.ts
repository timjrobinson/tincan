// Stand-ins for the world around the state layer, for tests: a core whose answers are
// given by hand and in any order, a clock, storage and a window that is or is not looked at.

import { ApiError } from "../api/core";
import type { AppState, CoreEvent, Message, Room } from "../api/types";
import { createApp } from "./app";
import { defaultSettings, type Deps } from "./model";
import { createPrefs } from "./prefs";

export type Call = {
  cmd: string;
  args: Record<string, unknown>;
  resolve(value: unknown): void;
  reject(err: unknown): void;
};

export const room = (id: string, channels: [number, number?][] = [[1]], more: Partial<Room> = {}): Room => ({
  id,
  invite: id,
  accepting: true,
  declined: 0,
  name: `Room ${id}`,
  status: "joined",
  is_owner: false,
  mine: false,
  channels: channels.map(([cid, latest_ts]) => ({ id: cid, kind: "text", name: `c${cid}`, latest_ts: latest_ts ?? 0 })),
  members: [],
  join_requests: [],
  voice: [],
  ...more,
});

export const msg = (seq: number, ts = seq, more: Partial<Message> = {}): Message => ({
  id: `a:${seq}`,
  channel: 1,
  author: "a",
  ts,
  kind: "text",
  text: `m${seq}`,
  image: null,
  ...more,
});

export const snapshot = (rooms: Room[] = [room("r")]): AppState => ({
  me: { id: "me", device: "dev", name: "Me", devices: 1 },
  rooms,
  voice: null,
  settings: defaultSettings,
});

/// Lets everything that is ready to run, run.
export const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

export function harness(opts: { stored?: Record<string, string> } = {}) {
  const calls: Call[] = [];
  /// Commands answered at once, by name. Anything else waits in `calls` to be answered.
  const auto: Record<string, (args: Record<string, unknown>) => unknown> = {
    set_focus: () => null,
  };
  const stored = new Map(Object.entries(opts.stored ?? {}));
  let emit: (event: CoreEvent) => void = () => {};
  const timers: (() => void)[] = [];
  const world = { focused: true, visible: true, now: 1_000_000 };

  /// The desktop app's own commands. A test replaces the ones it cares about.
  const shell: Deps["shell"] = {
    appInfo: async () => null,
    streamInfo: async () => ({ supported: false, sources: [], game: null }),
    streamStart: async () => {},
    streamStop: async () => {},
    installUpdate: async () => {},
  };

  const deps: Deps = {
    invoke: (<T>(cmd: string, args: object = {}) => {
      const a = args as Record<string, unknown>;
      if (cmd in auto) {
        try {
          return Promise.resolve(auto[cmd](a) as T);
        } catch (err) {
          return Promise.reject(err);
        }
      }
      return new Promise<T>((resolve, reject) => {
        calls.push({ cmd, args: a, resolve: resolve as (v: unknown) => void, reject });
      });
    }) as Deps["invoke"],
    subscribe: async (onEvent) => {
      emit = onEvent;
      return () => {
        emit = () => {};
      };
    },
    shell,
    prefs: createPrefs({
      getItem: (k) => stored.get(k) ?? null,
      setItem: (k, v) => void stored.set(k, v),
    }),
    now: () => world.now,
    focused: () => world.focused,
    visible: () => world.visible,
    onFocus: () => () => {},
    onVisibility: () => () => {},
    later: (fn) => void timers.push(fn),
    applyTheme: () => {},
  };
  const app = createApp(deps);

  /// The calls of one command that are still waiting, oldest first.
  const waiting = (cmd: string) => calls.filter((c) => c.cmd === cmd);
  /// Answers the oldest waiting call of a command.
  const answer = async (cmd: string, value: unknown) => {
    const at = calls.findIndex((c) => c.cmd === cmd);
    if (at < 0) throw new Error(`nothing is waiting for ${cmd}`);
    calls.splice(at, 1)[0].resolve(value);
    await settle();
  };
  const fail = async (cmd: string, message = "it broke", code = "error") => {
    const at = calls.findIndex((c) => c.cmd === cmd);
    if (at < 0) throw new Error(`nothing is waiting for ${cmd}`);
    calls.splice(at, 1)[0].reject(new ApiError(message, code));
    await settle();
  };

  return {
    app,
    get: app.store.get,
    calls,
    auto,
    shell,
    stored,
    world,
    timers,
    waiting,
    answer,
    fail,
    emit: (event: CoreEvent) => emit(event),
    /// Starts the app against a snapshot, leaving the first page of the open channel
    /// waiting to be answered.
    async boot(state: AppState = snapshot()) {
      void app.start();
      await settle();
      await answer("get_state", state);
    },
  };
}
