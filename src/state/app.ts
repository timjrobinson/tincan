// The interface's state and everything that changes it: commands sent to the core, and
// the core's events folded in. `createApp` is given its surroundings (`Deps`), so the
// same code runs in the window and under test. Components use the instance in
// `./index.ts`.
//
// Order of things at start, and after anything that says events were missed (`resync`):
// events are already being delivered, they are held back while the snapshot is fetched,
// the snapshot replaces what was known, then the held events are applied in order. An
// event is never older than the snapshot's view of the same thing by the time it is
// applied last, so nothing is lost and nothing stale stays.

import { errorText, toApiError } from "../api/core";
import type { AppState, CoreEvent, Game, MyVoice, Room, Settings } from "../api/types";
import { createHistory } from "./history";
import { initialState, type Deps, type Pane, type Result, type State, type Theme, type Toast } from "./model";
import { createStore } from "./store";

const TOAST_MS = 5000;
/// A stream is not announced under a new name more often than this: every announcement
/// goes to the whole voice channel.
const RETITLE_MS = 15_000;
/// How long after someone starts watching the encoder is asked about once more: it is
/// started for the first viewer and takes a moment to say what it is.
const ENCODER_MS = 2000;

export type App = ReturnType<typeof createApp>;

export function createApp(deps: Deps) {
  const store = createStore<State>(initialState(deps.prefs));
  const history = createHistory(store, deps);
  const get = store.get;
  const set = store.set;

  let toastId = 0;
  function toast(text: string, kind: Toast["kind"] = "error") {
    const id = ++toastId;
    set({ toasts: [...get().toasts, { id, text, kind }] });
    deps.later(() => set({ toasts: get().toasts.filter((t) => t.id !== id) }), TOAST_MS);
  }

  /// Runs a command, reporting a failure to the person instead of throwing.
  async function run<T = null>(cmd: string, args: object = {}): Promise<Result<T>> {
    try {
      return { ok: true, value: await deps.invoke<T>(cmd, args) };
    } catch (err) {
      const error = toApiError(err);
      toast(error.message);
      return { ok: false, error };
    }
  }

  /// Tells the core which chatroom is in front of the person. With data saver on, that is
  /// the one it keeps connected.
  function tellFocus() {
    const room = deps.visible() ? get().roomId : null;
    void deps.invoke("set_focus", { room }).catch(() => {});
  }

  function selectRoom(roomId: string | null) {
    if (roomId) deps.prefs.setRoom(roomId);
    set({ roomId });
    tellFocus();
    history.ensure(true);
  }

  function selectChannel(room: string, channel: number) {
    const channelByRoom = { ...get().channelByRoom, [room]: channel };
    deps.prefs.setChannels(channelByRoom);
    set({ channelByRoom, pane: null });
    history.ensure(true);
  }

  // Settings. The core numbers every write (`rev`); answers and events can cross on the
  // way here, and only one at least as new as what is held is taken.

  function applySettings(settings: Settings) {
    if ((settings.rev ?? 0) >= (get().settings.rev ?? 0)) set({ settings });
  }

  async function settle(cmd: string, args: object) {
    const done = await run<Settings>(cmd, args);
    if (done.ok && done.value) applySettings(done.value);
    return done.ok;
  }

  // Showing and watching a screen.

  let watchId = 0;

  function stopWatching() {
    if (get().watching) set({ watching: null });
  }

  /// Counts the `game` events. What a `stream_info` answers about the game is older than
  /// any event that came in while it was on its way.
  let gameEvents = 0;

  async function loadScreens() {
    const before = gameEvents;
    try {
      const info = await deps.shell.streamInfo();
      const showing = (get().voice?.stream ?? null) !== null;
      set({
        screens: {
          ...info,
          game: gameEvents === before ? info.game : get().screens.game,
          encoding: showing ? (info.encoding ?? null) : null,
        },
      });
      // After a reload of the window: the stream it finds running may be a game's.
      const game = get().screens.game;
      if (!fromGame && game && get().voice?.stream === game.title) fromGame = game;
      followGame();
    } catch {
      // Nothing to show with, then.
    }
  }

  // A stream started from the offer of a game carries the game's name. The stream is of
  // the whole screen and outlives the game, so the name is kept true here: when the game
  // is gone the stream is announced again as a plain screen, and when its window is
  // called something else, under that. Announcing again cuts off whoever is watching
  // (they have to ask again), so a mere change of name waits until nobody is; a game
  // that has gone does not, since what they would go on seeing under its name is not it.

  /// The game our stream was started from, as it was last announced.
  let fromGame: Game | null = null;
  let retitledAt = -RETITLE_MS;
  let retitleQueued = false;

  function followGame() {
    const voice = get().voice;
    const from = fromGame;
    if (!voice || voice.stream === null || !from) return;
    const game = get().screens.game;
    const now = game && game.source === from.source ? game : null;
    if (now?.title === from.title) return;
    if (now) {
      if (voice.viewers.length > 0) return;
      const wait = retitledAt + RETITLE_MS - deps.now();
      if (wait > 0) {
        if (!retitleQueued) {
          retitleQueued = true;
          deps.later(() => {
            retitleQueued = false;
            followGame();
          }, wait);
        }
        return;
      }
      retitledAt = deps.now();
    }
    fromGame = now;
    void deps.shell.streamStart(from.source, now?.title).catch((err) => toast(errorText(err)));
  }

  function putVoice(voice: MyVoice | null) {
    const was = get().voice;
    const showing = (voice?.stream ?? null) !== null;
    // Screens may have been plugged in since we last looked.
    if (voice && !was) void loadScreens();
    if (!voice) stopWatching();
    if (!showing) fromGame = null;
    const screens = get().screens;
    set({
      voice,
      speaking: voice ? get().speaking : {},
      // The shell only looks for games while in a voice channel, and only a stream that
      // is running has an encoder.
      screens: { ...screens, game: voice ? screens.game : null, encoding: showing ? screens.encoding : null },
    });
    // The encoder is started for the first person who watches.
    if (showing && voice!.viewers.length > 0 && !(was?.viewers.length && was.stream !== null)) {
      void loadScreens();
      deps.later(() => {
        if (get().voice?.viewers.length && !get().screens.encoding) void loadScreens();
      }, ENCODER_MS);
    }
    followGame();
  }

  function putRoom(room: Room) {
    set({ rooms: { ...get().rooms, [room.id]: room } });
    history.noteRoom(room);
    // What we were watching is over once they stop showing or leave the channel.
    const w = get().watching;
    if (w?.room === room.id && !room.voice.some((v) => v.id === w.device && v.stream !== null)) {
      stopWatching();
    }
    const s = get();
    if (!s.roomId || !s.rooms[s.roomId]) selectRoom(room.id);
    else if (room.id === s.roomId) history.ensure(false);
  }

  function removeRoom(room: string) {
    const rooms = { ...get().rooms };
    delete rooms[room];
    set({
      rooms,
      ...history.dropRoom(room),
      watching: get().watching?.room === room ? null : get().watching,
    });
    if (get().roomId === room) selectRoom(Object.keys(rooms)[0] ?? null);
  }

  function handle(event: CoreEvent) {
    switch (event.type) {
      case "profile":
        set({ me: event.me });
        break;
      case "room":
        putRoom(event.room);
        break;
      case "room_removed":
        removeRoom(event.room_id);
        break;
      case "message":
        history.receive(event.room_id, event.message);
        break;
      case "image":
        // Show it wherever a loaded message was waiting for it.
        history.patchImage(event.room_id, event.hash, { available: true, held: false });
        break;
      case "settings":
        applySettings(event.settings);
        break;
      case "link_done":
        set({ linked: { ...get().linked, [event.code]: true } });
        break;
      case "my_voice":
        putVoice(event.voice);
        break;
      case "game":
        gameEvents++;
        set({ screens: { ...get().screens, game: event.game } });
        followGame();
        break;
      case "stream_error":
        toast(`Showing your screen stopped: ${event.message}`);
        break;
      case "stream_ended":
        // Only the attempt that is running now. One that was given up for another may
        // still be reported as over.
        if (
          get().watching?.device === event.device &&
          (event.watch === undefined || event.watch === watchId)
        ) {
          stopWatching();
          toast("The stream ended", "info");
        }
        break;
      case "speaking":
        set({ speaking: Object.fromEntries(event.ids.map((id) => [id, true as const])) });
        break;
      case "audio_error":
        toast(event.message);
        break;
      case "update_ready": {
        const app = get().app;
        if (app) set({ app: { ...app, update_ready: event.version } });
        break;
      }
      case "resync":
        void refresh().catch((err) => toast(errorText(err)));
        break;
    }
  }

  // Snapshots. While one is being fetched, events wait in `held`.

  let refreshing: Promise<void> | null = null;
  let again = false;
  let held: CoreEvent[] = [];

  function receive(event: CoreEvent) {
    if (!refreshing) handle(event);
    else if (event.type === "resync") again = true;
    else held.push(event);
  }

  function applySnapshot(app: AppState) {
    const rooms = Object.fromEntries(app.rooms.map((r) => [r.id, r]));
    const w = get().watching;
    // Whatever was loaded may have holes in it now.
    set({
      me: app.me,
      rooms,
      voice: app.voice,
      ...history.reset(),
      watching: w && rooms[w.room] ? w : null,
      ready: true,
      failed: null,
    });
    applySettings(app.settings);
    app.rooms.forEach(history.noteRoom);
    const roomId = get().roomId;
    if (!roomId || !rooms[roomId]) selectRoom(app.rooms[0]?.id ?? null);
    else {
      tellFocus();
      history.ensure(true);
    }
  }

  /// Fetches everything afresh. Asked for again while one is running, it runs once more
  /// when that one is done rather than twice at once.
  function refresh(): Promise<void> {
    if (refreshing) {
      again = true;
      return refreshing;
    }
    refreshing = (async () => {
      try {
        do {
          again = false;
          held = [];
          applySnapshot(await deps.invoke<AppState>("get_state"));
          const waiting = held;
          held = [];
          waiting.forEach(handle);
        } while (again);
      } finally {
        refreshing = null;
        // After a failure these would otherwise be lost: better late than not at all.
        const waiting = held;
        held = [];
        waiting.forEach(handle);
      }
    })();
    return refreshing;
  }

  /// Connects to the core. Returns what undoes it.
  async function start(): Promise<() => void> {
    let stopped = false;
    let unsubscribe = () => {};
    const offFocus = deps.onFocus(history.markCurrentRead);
    const offVisibility = deps.onVisibility(tellFocus);
    const stop = () => {
      stopped = true;
      unsubscribe();
      offFocus();
      offVisibility();
    };
    try {
      unsubscribe = await deps.subscribe((event) => !stopped && receive(event));
      if (stopped) unsubscribe();
      await refresh();
      set({ app: await deps.shell.appInfo().catch(() => null) });
      void loadScreens();
    } catch (err) {
      set({ failed: errorText(err) });
    }
    return stop;
  }

  return {
    store,
    start,
    refresh,
    toast,
    run,
    selectRoom,
    selectChannel,
    setPane: (pane: Pane) => set({ pane }),
    loadOlder: history.loadOlder,
    setAtBottom: history.setAtBottom,

    setTheme(theme: Theme) {
      deps.prefs.setTheme(theme);
      deps.applyTheme(theme);
      set({ theme });
    },

    /// Changes some of the plain settings. The new ones come back from the core.
    updateSettings: (patch: Partial<Settings>) => settle("set_settings", { settings: patch }),
    /// Starts or stops ignoring a person: nothing of theirs is taken in while it lasts.
    setIgnored: (person: string, ignored: boolean) => settle("set_ignored", { person, ignored }),
    setRoomMuted: (room: string, muted: boolean) => settle("set_room_muted", { room, muted }),
    /// How loud one person is in voice, in percent. 100 is as they come.
    setVolume: (person: string, volume: number) => settle("set_volume", { person, volume }),

    /// Asks for an image that was held back for its size, its age, or being one of too many.
    async fetchImage(room: string, hash: string) {
      // Marked as on its way first: it can arrive before the command has even returned.
      history.patchImage(room, hash, { available: false, held: false });
      const done = await run("fetch_image", { room, hash });
      if (!done.ok) history.patchImage(room, hash, { available: false, held: true });
    },
    /// An image that was here is not any more. It can be asked for again.
    imageGone: (room: string, hash: string) =>
      history.patchImage(room, hash, { available: false, held: true }),

    /// Shows a screen to the voice channel: the one picked, or the main one.
    async showScreen(source?: string) {
      fromGame = null;
      try {
        await deps.shell.streamStart(source);
      } catch (err) {
        toast(errorText(err));
      }
    },
    /// Shows the screen the game that was noticed is on, under the game's name. The game
    /// is read now, not when the offer was drawn: it may have changed since.
    async showGame() {
      const game = get().screens.game;
      if (!game) return;
      fromGame = null;
      try {
        await deps.shell.streamStart(game.source, game.title);
      } catch (err) {
        toast(errorText(err));
        return;
      }
      // Only now: until it is announced there is no stream for the name to belong to.
      if ((get().voice?.stream ?? null) !== null) {
        fromGame = game;
        followGame();
      }
    },
    stopShowing: () => {
      fromGame = null;
      return deps.shell.streamStop().catch(() => {});
    },
    watchStream: (room: string, device: string) => set({ watching: { room, device }, pane: null }),
    stopWatching,
    /// A number for the next attempt at watching: larger than any before it, also across
    /// a reload of the window, which the shell outlives.
    newWatch: () => (watchId = Math.max(watchId + 1, deps.now())),

    /// Installs the update that is waiting. One at a time, whichever button asked.
    async installUpdate() {
      if (get().installing) return;
      set({ installing: true });
      try {
        await deps.shell.installUpdate();
      } catch (err) {
        toast(errorText(err));
      }
      set({ installing: false });
    },
  };
}
