// What the core says, as JSON. These mirror the view structs in `crates/core` (the
// `*View` types and `UiEvent`); the shells add a few events of their own.

export type ChannelKind = "text" | "voice";
/// `latest_ts` is when the newest message stored in the channel was written, 0 if none.
export type Channel = { id: number; kind: ChannelKind; name: string; latest_ts?: number };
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
  /// The chatroom was made on this device.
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
  /// Goes up with every write. A snapshot older than the one held is not applied.
  rev?: number;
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
export type AppState = { me: Profile; rooms: Room[]; voice: MyVoice | null; settings: Settings };
/// A code that makes another device this person, and when it stops working.
export type LinkOffer = { code: string; expires: number };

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

export type CoreEvent =
  | { type: "profile"; me: Profile }
  | { type: "room"; room: Room }
  | { type: "room_removed"; room_id: string }
  | { type: "message"; room_id: string; message: Message }
  | { type: "image"; room_id: string; hash: string }
  | { type: "my_voice"; voice: MyVoice | null }
  | { type: "settings"; settings: Settings }
  /// A device used the link code this one was showing.
  | { type: "link_done"; code: string }
  | { type: "speaking"; ids: string[] }
  | { type: "audio_error"; message: string }
  | { type: "update_ready"; version: string }
  | { type: "game"; game: Game | null }
  | { type: "stream_error"; message: string }
  /// `watch` is the number `stream_watch` was given.
  | { type: "stream_ended"; device: string; watch?: number }
  | { type: "resync" }
  /// The core has stopped (the app is closing or restarting to update).
  | { type: "closed" };

/// Command errors the interface acts on, rather than only showing. Anything else is "error".
export type ErrorCode = "locked" | "bad_password" | "not_here" | "in_use" | "error";
