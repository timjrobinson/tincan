// The desktop app's own commands, which are not part of the core: opening links, the
// clipboard, updates, sound devices and showing or watching a screen. The browser dev
// client has none of them and each says here what it does instead.

import { inTauri, toApiError } from "./core";
import type { AppInfo, AudioDevices, StreamInfo } from "./types";

async function shell<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  try {
    return await invoke<T>(cmd, args);
  } catch (err) {
    throw toApiError(err);
  }
}

/// Opens a web address in the system's browser. Anything but http and https is refused.
export async function openExternal(url: string) {
  if (!/^https?:\/\//i.test(url)) throw new Error("Only web links can be opened");
  if (inTauri) {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    try {
      await openUrl(url);
    } catch (err) {
      throw toApiError(err);
    }
  } else {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

/// Puts text on the clipboard. Says whether it got there.
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const el = document.createElement("textarea");
    el.value = text;
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    try {
      return document.execCommand("copy");
    } catch {
      return false;
    } finally {
      el.remove();
    }
  }
}

/// What voice can be played on and recorded from. Only the desktop app has sound.
export const audioDevices = () => shell<AudioDevices>("audio_devices");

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

/// Starts watching what a device in our voice channel is showing. `watch` is a number of
/// the caller's, larger each time, that names this attempt from here on: it is what
/// `streamUnwatch` stops and what the `stream_ended` event carries. Every encoded frame is
/// handed to `onFrame`: a byte of flags (1: key frame), eight of timestamp (microseconds,
/// little endian), then H.264.
export async function streamWatch(
  room: string,
  device: string,
  watch: number,
  onFrame: (frame: ArrayBuffer) => void,
) {
  const { invoke, Channel } = await import("@tauri-apps/api/core");
  const frames = new Channel<ArrayBuffer | Uint8Array | number[]>();
  frames.onmessage = (data) => {
    if (data instanceof ArrayBuffer) onFrame(data);
    else if (data instanceof Uint8Array) onFrame(data.slice().buffer);
    else onFrame(new Uint8Array(data).buffer);
  };
  try {
    await invoke("stream_watch", { room, device, watch, frames });
  } catch (err) {
    throw toApiError(err);
  }
}
/// Stops that attempt, and only that one: a later one is left alone.
export const streamUnwatch = (watch: number) => shell<void>("stream_unwatch", { watch });
