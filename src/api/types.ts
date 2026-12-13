// What the core says, as JSON. The core's own types are written from the Rust structs
// (`core.gen.ts`, see `crates/core/src/view.rs`); here are those the shells add.

import type { UiEvent } from "./core.gen";

export type {
  AppState,
  Channel,
  ChannelKind,
  ImageRef,
  JoinRequest,
  LinkOffer,
  Member,
  Message,
  MyVoice,
  Profile,
  Room,
  RoomStatus,
  Settings,
  VoiceParticipant,
} from "./core.gen";

/// A screen of this computer that can be shown.
export type Screen = { id: string; name: string; width: number; height: number; primary: boolean };
/// Something in full screen that looks worth showing, and the screen it is on.
export type Game = { title: string; source: string };
/// `encoding` says what is encoding our stream and, if that is software, why the graphics
/// card was passed over. Null until someone watches.
export type StreamInfo = { supported: boolean; sources: Screen[]; game: Game | null; encoding?: string | null };
export type AppInfo = { version: string; updates: boolean; update_ready: string | null };
export type AudioDevice = { id: string; name: string };
export type AudioDevices = { inputs: AudioDevice[]; outputs: AudioDevice[] };

/// Everything that arrives as an event: the core's, and what the desktop shell adds.
export type CoreEvent =
  | UiEvent
  | { type: "speaking"; ids: string[] }
  | { type: "audio_error"; message: string }
  | { type: "update_ready"; version: string }
  | { type: "game"; game: Game | null }
  | { type: "stream_error"; message: string }
  /// `watch` is the number `stream_watch` was given.
  | { type: "stream_ended"; device: string; watch?: number };

/// Command errors the interface acts on, rather than only showing. Anything else is "error".
export type ErrorCode = "locked" | "bad_password" | "not_here" | "in_use" | "error";
