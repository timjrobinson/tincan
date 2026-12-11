// Talks to the Rust core. Inside the desktop app that is a Tauri command and event; in a
// browser tab served by `tincan-dev` it is HTTP and server-sent events. Same commands, same
// events either way.

export type ChannelKind = "text" | "voice";
export type Channel = { id: number; kind: ChannelKind; name: string };
export type Member = {
  id: string;
  name: string;
  active: boolean;
  online: boolean;
  is_owner: boolean;
  devices: number;
  /// The name they had before, and when they changed it (by their clock).
  was: string | null;
  renamed_at: number;
};
/// `id` is the device asking, which is what to approve or deny; `person` is who it belongs to.
export type JoinRequest = { id: string; person: string; name: string; ts: number };
/// `id` is the device in the channel, `member` the person it belongs to.
/// `stream` is set while the device is showing its screen to the channel: what it calls it.
export type VoiceParticipant = {
  id: string;
  member: string;
  channel: number;
  muted: boolean;
  stream: string | null;
};
export type RoomStatus = "joined" | "pending" | "denied" | "removed";
export type Room = {
  id: string;
  /// What to give someone who should join: the ID, plus the part the owner can replace.
  invite: string;
  /// Owner only: whether strangers may ask to join, and how many were declined for good.
  accepting: boolean;
  declined: number;
  name: string;
  status: RoomStatus;
  /// This device holds the chatroom's key.
  is_owner: boolean;
  /// The chatroom is ours, perhaps through another of our devices.
  mine: boolean;
  channels: Channel[];
  members: Member[];
  join_requests: JoinRequest[];
  voice: VoiceParticipant[];
};
export type Message = {
  id: string;
  channel: number;
  author: string;
  ts: number;
  kind: "text" | "system";
  text: string;
  image: ImageRef | null;
};
export type ImageRef = {
  hash: string;
  width: number;
  height: number;
  size: number;
  available: boolean;
  /// Not here and not on its way: it is fetched when asked for.
  held: boolean;
  /// A small preview, as a `data:` address.
  thumb: string | null;
};
/// Kept by the core, on this device only.
export type Settings = {
  data_saver: boolean;
  /// The largest image fetched without being asked for, in bytes.
  auto_image_bytes: number;
  image_cache_mb: number;
  /// People whose messages, pictures and voice are not taken in.
  ignored: string[];
  /// Chatrooms that do not show as unread.
  muted_rooms: string[];
  /// Voice volume per person, in percent, where it is not 100.
  volumes: Record<string, number>;
  /// The chosen output and microphone, as `audioDevices` names them. Empty: the default.
  audio_out: string;
  audio_in: string;
  /// How this device shows its screen: lines at most (720, 1080, 1440, 2160) and frames a
  /// second (30, 60).
  stream_height: number;
  stream_fps: number;
};
/// `id` is the person, the same on all of their devices; `device` is this one.
export type Profile = { id: string; device: string; name: string | null; devices: number };
/// `stream` is set while this device shows its screen; `viewers` are the people watching.
export type MyVoice = {
  room: string;
  channel: number;
  muted: boolean;
  stream: string | null;
  viewers: string[];
};
/// A screen of this computer that can be shown.
export type Screen = { id: string; name: string; width: number; height: number; primary: boolean };
/// Something in full screen that looks worth showing, and the screen it is on.
export type Game = { title: string; source: string };
export type StreamInfo = { supported: boolean; sources: Screen[]; game: Game | null };
export type AppState = { me: Profile; rooms: Room[]; voice: MyVoice | null; settings: Settings };

export type CoreEvent =
  | { type: "profile"; me: Profile }
  | { type: "room"; room: Room }
  | { type: "room_removed"; room_id: string }
  | { type: "message"; room_id: string; message: Message }
  | { type: "image"; room_id: string; hash: string }
  | { type: "my_voice"; voice: MyVoice | null }
  | { type: "settings"; settings: Settings }
  | { type: "speaking"; ids: string[] }
  | { type: "audio_error"; message: string }
  | { type: "update_ready"; version: string }
  | { type: "game"; game: Game | null }
  | { type: "stream_error"; message: string }
  | { type: "stream_ended"; device: string }
  | { type: "resync" };

export const inTauri = "__TAURI_INTERNALS__" in window;

export async function invoke<T = null>(cmd: string, args: object = {}): Promise<T> {
  if (inTauri) {
    const { invoke } = await import("@tauri-apps/api/core");
    try {
      return await invoke<T>("api", { cmd, args });
    } catch (err) {
      throw new Error(String(err));
    }
  }
  const res = await fetch(`/api/invoke/${cmd}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(args),
  });
  const body = await res.json().catch(() => null);
  if (!res.ok) throw new Error(body?.error ?? `request failed (${res.status})`);
  return body as T;
}

export async function subscribe(onEvent: (event: CoreEvent) => void): Promise<() => void> {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<CoreEvent>("tincan-event", (e) => onEvent(e.payload));
  }
  const source = new EventSource("/api/events");
  source.onmessage = (e) => onEvent(JSON.parse(e.data));
  // The browser reconnects by itself; anything sent meanwhile is gone, so start over.
  let dropped = false;
  source.onerror = () => (dropped = true);
  source.onopen = () => {
    if (dropped) onEvent({ type: "resync" });
    dropped = false;
  };
  return () => source.close();
}

export async function openExternal(url: string) {
  if (!/^https?:\/\//i.test(url)) return;
  if (inTauri) {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } else {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

export async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const el = document.createElement("textarea");
    el.value = text;
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    document.execCommand("copy");
    el.remove();
  }
}

export type AppInfo = { version: string; updates: boolean; update_ready: string | null };

// The desktop app's own commands. The browser dev client has no installer to update.
async function shell<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  try {
    return await invoke<T>(cmd, args);
  } catch (err) {
    throw new Error(String(err));
  }
}

export type AudioDevice = { id: string; name: string };
/// What voice can be played on and recorded from. Only the desktop app has sound.
export const audioDevices = () =>
  shell<{ inputs: AudioDevice[]; outputs: AudioDevice[] }>("audio_devices");

export const appInfo = () =>
  inTauri ? shell<AppInfo>("app_info") : Promise.resolve<AppInfo | null>(null);
/// Resolves to the version that is ready to install, or null when up to date.
export const checkUpdate = () => shell<string | null>("check_update");
/// Installs the downloaded update and restarts the app.
export const installUpdate = () => shell<void>("install_update");

/// Whether this computer can show its screen, and what there is to show. Only the desktop
/// app can; the browser dev client and phones cannot.
export const streamInfo = () =>
  inTauri
    ? shell<StreamInfo>("stream_info")
    : Promise.resolve<StreamInfo>({ supported: false, sources: [], game: null });
/// Starts showing a screen (the main one unless told which) to the voice channel we are in.
export const streamStart = (source?: string, title?: string) =>
  shell<void>("stream_start", { source: source ?? null, title: title ?? null });
export const streamStop = () => shell<void>("stream_stop");

/// Starts watching what a device in our voice channel is showing. Every encoded frame is
/// handed to `onFrame`: a byte of flags (1: key frame), eight of timestamp (microseconds,
/// little endian), then H.264. Watching something else, or `streamUnwatch`, ends it.
export async function streamWatch(room: string, device: string, onFrame: (frame: ArrayBuffer) => void) {
  const { invoke, Channel } = await import("@tauri-apps/api/core");
  const frames = new Channel<ArrayBuffer | Uint8Array | number[]>();
  frames.onmessage = (data) => {
    if (data instanceof ArrayBuffer) onFrame(data);
    else if (data instanceof Uint8Array) onFrame(data.slice().buffer);
    else onFrame(new Uint8Array(data).buffer);
  };
  try {
    await invoke("stream_watch", { room, device, frames });
  } catch (err) {
    throw new Error(String(err));
  }
}
export const streamUnwatch = () => shell<void>("stream_unwatch");
