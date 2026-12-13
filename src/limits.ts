// Limits the core enforces, mirrored here so the interface can stop short of them. Keep
// each in step with the constant of the same name in `crates/core/src/event.rs`.

/// MAX_TEXT_LEN: characters (Unicode scalar values, not UTF-16 units) in one message.
export const MAX_TEXT_LEN = 8000;
/// MAX_NAME_LEN: characters in a person's, a chatroom's or a channel's name.
export const MAX_NAME_LEN = 32;
/// MAX_IMAGE_BYTES.
export const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
/// MAX_THUMB_BYTES: the preview sent along with a picture.
export const MAX_THUMB_BYTES = 12 * 1024;
/// The reducer clamps a picture's stated size to this many pixels a side.
export const MAX_IMAGE_EDGE = 16384;

// The interface's own choices, deliberately stricter than the core's.

/// A picture with more pixels than this is scaled down before it goes: nobody reading a
/// chat needs a full camera frame, and everyone in the room would have to fetch it.
export const SCALE_ABOVE_PIXELS = 16_000_000;
/// The longest side of a picture that was scaled down.
export const SCALED_EDGE = 2560;
export const THUMB_EDGE = 96;
/// Pictures attached to one message being written.
export const MAX_ATTACHMENTS = 10;
/// Messages fetched at a time.
export const PAGE = 80;

/// Cuts text to at most `max` characters as the core counts them. (`maxLength` on a field
/// counts UTF-16 units instead, so it would stop an emoji-heavy message at half the limit.)
export function clip(text: string, max: number): string {
  if (text.length <= max) return text;
  let count = 0;
  let end = 0;
  for (const ch of text) {
    if (++count > max) break;
    end += ch.length;
  }
  return text.slice(0, end);
}
