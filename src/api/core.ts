// Talks to the Rust core. Inside the desktop app that is a Tauri command and event; in a
// browser tab served by `tincan-dev` it is HTTP and server-sent events. Same commands, same
// events either way.

import type { CoreEvent, ErrorCode } from "./types";

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/// A command the core or the shell refused. `code` is what to act on; `message` is for
/// the person.
export class ApiError extends Error {
  readonly code: ErrorCode | string;
  constructor(message: string, code: ErrorCode | string = "error") {
    super(message);
    this.name = "ApiError";
    this.code = code;
  }
}

/// Makes an `ApiError` of whatever a transport threw: `{ code, message }`, the dev
/// server's `{ error, code }`, a bare string, or an `Error`.
export function toApiError(err: unknown): ApiError {
  if (err instanceof ApiError) return err;
  if (err instanceof Error) return new ApiError(err.message);
  if (err && typeof err === "object") {
    const e = err as { code?: unknown; message?: unknown; error?: unknown };
    const message = typeof e.message === "string" ? e.message : typeof e.error === "string" ? e.error : null;
    if (message !== null) return new ApiError(message, typeof e.code === "string" ? e.code : "error");
  }
  return new ApiError(typeof err === "string" ? err : String(err));
}

/// What to show a person for something caught.
export const errorText = (err: unknown) => toApiError(err).message;
export const errorCode = (err: unknown) => toApiError(err).code;

export type Invoke = <T = null>(cmd: string, args?: object) => Promise<T>;
export type Subscribe = (onEvent: (event: CoreEvent) => void) => Promise<() => void>;

export const invoke: Invoke = async <T = null>(cmd: string, args: object = {}): Promise<T> => {
  if (inTauri) {
    const { invoke } = await import("@tauri-apps/api/core");
    try {
      return await invoke<T>("api", { cmd, args });
    } catch (err) {
      throw toApiError(err);
    }
  }
  let res: Response;
  try {
    res = await fetch(`/api/invoke/${cmd}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(args),
    });
  } catch (err) {
    throw toApiError(err);
  }
  const body = await res.json().catch(() => null);
  if (!res.ok) throw toApiError(body ?? `request failed (${res.status})`);
  return body as T;
};

/// How long the browser client waits for its event stream to open before going on anyway.
const SSE_OPEN_MS = 5000;

/// Starts delivering events. Resolves once they are flowing, so that a snapshot asked for
/// afterwards cannot be newer than an event that was missed.
export const subscribe: Subscribe = async (onEvent) => {
  if (inTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<CoreEvent>("tincan-event", (e) => onEvent(e.payload));
  }
  const source = new EventSource("/api/events");
  source.onmessage = (e) => onEvent(JSON.parse(e.data));
  // The browser reconnects by itself; anything sent meanwhile is gone, so start over.
  // Listened for from the start: the connection can drop while it is first awaited.
  let dropped = false;
  source.onerror = () => (dropped = true);
  source.onopen = () => {
    if (dropped) onEvent({ type: "resync" });
    dropped = false;
  };
  await new Promise<void>((opened) => {
    const timer = setTimeout(opened, SSE_OPEN_MS);
    source.addEventListener(
      "open",
      () => {
        clearTimeout(timer);
        opened();
      },
      { once: true },
    );
  });
  return () => source.close();
};
