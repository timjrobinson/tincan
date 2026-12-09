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
};
export type JoinRequest = { id: string; name: string; ts: number };
export type VoiceParticipant = { id: string; channel: number; muted: boolean };
export type RoomStatus = "joined" | "pending" | "denied" | "removed";
export type Room = {
  id: string;
  name: string;
  status: RoomStatus;
  is_owner: boolean;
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
};
export type Profile = { id: string; name: string | null };
export type MyVoice = { room: string; channel: number; muted: boolean };
export type AppState = { me: Profile; rooms: Room[]; voice: MyVoice | null };

export type CoreEvent =
  | { type: "profile"; me: Profile }
  | { type: "room"; room: Room }
  | { type: "room_removed"; room_id: string }
  | { type: "message"; room_id: string; message: Message }
  | { type: "my_voice"; voice: MyVoice | null }
  | { type: "speaking"; ids: string[] }
  | { type: "audio_error"; message: string }
  | { type: "update_ready"; version: string }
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
async function shell<T>(cmd: string): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  try {
    return await invoke<T>(cmd);
  } catch (err) {
    throw new Error(String(err));
  }
}

export const appInfo = () =>
  inTauri ? shell<AppInfo>("app_info") : Promise.resolve<AppInfo | null>(null);
/// Resolves to the version that is ready to install, or null when up to date.
export const checkUpdate = () => shell<string | null>("check_update");
/// Installs the downloaded update and restarts the app.
export const installUpdate = () => shell<void>("install_update");
