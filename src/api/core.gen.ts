// Written from the Rust types in crates/core (view.rs, settings.rs). Do not edit:
// TINCAN_WRITE_TYPES=1 cargo test -p tincan-core --lib types_for

export type ChannelKind = "text" | "voice";
/**
 * Where this device stands with a room. Not derived from the log: it is what the join
 * protocol and the log's effects on us have come to.
 */
export type RoomStatus = "pending" | "joined" | "denied" | "removed";
export type MessageKind = "text" | "system";
export type Channel = { id: number, kind: ChannelKind, name: string, 
/**
 * When the newest message stored for the channel was shown. 0: there is none.
 */
latest_ts: number, };
export type Member = { 
/**
 * The person. Their devices are not listed separately.
 */
id: string, name: string, 
/**
 * False once removed. Kept so old messages still show a name.
 */
active: boolean, 
/**
 * At least one of their devices is connected.
 */
online: boolean, is_owner: boolean, devices: number, 
/**
 * The name they had before this one, and when they changed it (their clock).
 */
was: string | null, renamed_at: number, };
export type JoinRequest = { 
/**
 * The device asking. Approve or deny with this.
 */
id: string, 
/**
 * Who it says it belongs to (checked); the same as `id` for a first device.
 */
person: string, name: string, ts: number, };
export type VoiceParticipant = { 
/**
 * The device that is in the channel.
 */
id: string, 
/**
 * The person it belongs to.
 */
member: string, channel: number, muted: boolean, 
/**
 * Set while the device is showing its screen to the channel: what it calls it.
 */
stream: string | null, };
export type Room = { id: string, 
/**
 * What to give someone who should join: the ID, and the replaceable part after it if
 * this device knows one.
 */
invite: string, 
/**
 * The owner is taking join requests. Only meaningful for the owner.
 */
accepting: boolean, 
/**
 * How many declined people are being turned away without asking. Owner only.
 */
declined: number, name: string, status: RoomStatus, 
/**
 * This device holds the room key.
 */
is_owner: boolean, 
/**
 * The room belongs to this person, perhaps through another of their devices.
 */
mine: boolean, channels: Array<Channel>, members: Array<Member>, 
/**
 * Only populated for the owner.
 */
join_requests: Array<JoinRequest>, voice: Array<VoiceParticipant>, };
export type ImageRef = { hash: string, width: number, height: number, size: number, 
/**
 * Whether the bytes have arrived yet.
 */
available: boolean, 
/**
 * Not here and not being fetched: too big, too old or too many for the settings. It
 * comes when asked for with `fetch_image`.
 */
held: boolean, 
/**
 * A small preview, as a `data:` address.
 */
thumb: string | null, };
export type Message = { id: string, channel: number, author: string, ts: number, kind: MessageKind, text: string, image: ImageRef | null, };
/**
 * What the person has chosen. The limits that follow from it are in `Policy`.
 */
export type Settings = { 
/**
 * For a metered or slow connection: fewer connections, small downloads only, and only
 * the chatroom being looked at stays connected.
 */
data_saver: boolean, 
/**
 * The largest image fetched without being asked for, in bytes. 0: none.
 */
auto_image_bytes: number, 
/**
 * How much room received images may take, in megabytes. The oldest go first.
 */
image_cache_mb: number, 
/**
 * People (hex IDs) whose messages, images and voice this device does not take.
 */
ignored: Array<string>, 
/**
 * Chatrooms (hex IDs) that do not show as unread.
 */
muted_rooms: Array<string>, 
/**
 * How loud each person (hex ID) is in voice, in percent. Absent: 100. 0: silent.
 */
volumes: Record<string, number>, 
/**
 * Where voice is played and which microphone is used, as the shell names its sound
 * devices. Empty: the system's default. The core only keeps these.
 */
audio_out: string, audio_in: string, 
/**
 * How this device shows its screen: pictures are scaled down to this many lines if
 * the screen has more (720, 1080, 1440 or 2160; 0 leaves it to the shell, which goes
 * by whether the graphics card can encode), this many a second (30 or 60). The core
 * only keeps these too.
 */
stream_height: number, stream_fps: number, 
/**
 * Goes up with every change, so that the interface can tell an older copy from a
 * newer one whatever order they reach it in.
 */
rev: number, };
export type Profile = { 
/**
 * The person: the same on all of their devices.
 */
id: string, 
/**
 * This device.
 */
device: string, name: string | null, 
/**
 * How many devices share this profile, this one included.
 */
devices: number, };
export type MyVoice = { room: string, channel: number, muted: boolean, 
/**
 * Set while this device is showing its screen to the channel.
 */
stream: string | null, 
/**
 * The people watching it.
 */
viewers: Array<string>, };
export type AppState = { me: Profile, rooms: Array<Room>, 
/**
 * The voice channel this client is in, if any.
 */
voice: MyVoice | null, settings: Settings, };
/**
 * What `link_start` hands the interface.
 */
export type LinkOffer = { 
/**
 * What the new device has to be given: this device's ID and a one-time token.
 */
code: string, 
/**
 * When it stops working, in milliseconds since 1970.
 */
expires: number, };
export type UiEvent = { "type": "profile", me: Profile, } | { "type": "room", room: Room, } | { "type": "room_removed", room_id: string, } | { "type": "message", room_id: string, message: Message, } | { "type": "image", room_id: string, hash: string, } | { "type": "my_voice", voice: MyVoice | null, } | { "type": "settings", settings: Settings, } | { "type": "link_done", code: string, } | { "type": "closed" } | { "type": "resync" };
