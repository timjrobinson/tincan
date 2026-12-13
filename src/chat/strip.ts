// Taking what is written *about* a picture out of its file, leaving the picture: where and
// when it was taken, with what, by whom, comments, editing history. Nothing is decoded or
// encoded again, so every pixel, the transparency and any animation stay exactly as they
// were. Pure functions over bytes; each gives back null for a file it cannot follow to
// its end, and the caller decides what to do then.
//
// Each format is handled by keeping what is known to be part of the picture and dropping
// the rest, not the other way round: a kind of note nobody has heard of yet is dropped too.

export type Kind = "png" | "jpeg" | "gif" | "webp";

const ascii = (bytes: Uint8Array, at: number, length: number) =>
  at + length <= bytes.length ? String.fromCharCode(...bytes.subarray(at, at + length)) : "";

/// What a file is, by how it begins. The name and the type the system gave it are not
/// asked: both can be wrong.
export function sniff(bytes: Uint8Array): Kind | null {
  if (ascii(bytes, 0, 8) === "\x89PNG\r\n\x1a\n") return "png";
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return "jpeg";
  if (ascii(bytes, 0, 6) === "GIF87a" || ascii(bytes, 0, 6) === "GIF89a") return "gif";
  if (ascii(bytes, 0, 4) === "RIFF" && ascii(bytes, 8, 4) === "WEBP") return "webp";
  return null;
}

function join(parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

// PNG: a signature, then chunks of [length, 4 bytes big endian][type, 4 letters][data]
// [checksum, 4 bytes]. A type that begins with a capital is needed to decode the picture;
// the others are extras, of which these change how it looks or moves.
const PNG_KEEP = new Set([
  "tRNS", "gAMA", "cHRM", "sRGB", "iCCP", "sBIT", "bKGD", "pHYs", "hIST", "sPLT", // colour and size
  "cICP", "mDCV", "cLLI", // colour, newer
  "acTL", "fcTL", "fdAT", // animation
]);

/// A PNG without its text (`tEXt`, `zTXt`, `iTXt`), EXIF (`eXIf`), date (`tIME`) and any
/// other chunk that is not part of the picture. Anything after the end of the picture is
/// dropped as well.
export function stripPng(bytes: Uint8Array): Uint8Array | null {
  if (sniff(bytes) !== "png") return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const parts = [bytes.subarray(0, 8)];
  let at = 8;
  while (at + 12 <= bytes.length) {
    const end = at + 12 + view.getUint32(at);
    const type = ascii(bytes, at + 4, 4);
    if (end > bytes.length || !/^[A-Za-z]{4}$/.test(type)) return null;
    const critical = type[0] >= "A" && type[0] <= "Z";
    if (critical || PNG_KEEP.has(type)) parts.push(bytes.subarray(at, end));
    at = end;
    if (type === "IEND") return join(parts);
  }
  return null;
}

// WebP: "RIFF", the length of what follows (4 bytes little endian), "WEBP", then chunks of
// [name, 4 letters][length, little endian][data, padded to an even length]. A file with
// extras starts with a `VP8X` chunk whose first byte says which extras are there.
const WEBP_KEEP = new Set(["VP8 ", "VP8L", "VP8X", "ALPH", "ANIM", "ANMF", "ICCP"]);
const [WEBP_EXIF, WEBP_XMP] = [0x08, 0x04];

/// A WebP without its EXIF and XMP chunks, or any other the picture does not need, still
/// or animated. Its header is corrected to say they are gone.
export function stripWebp(bytes: Uint8Array): Uint8Array | null {
  if (sniff(bytes) !== "webp") return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  // What the header says the file holds. More than that is not part of it; less is a
  // file cut short.
  const total = 8 + view.getUint32(4, true) + (view.getUint32(4, true) & 1);
  if (total > bytes.length + 1 || total < 12) return null;
  const stop = Math.min(total, bytes.length);
  const parts = [bytes.slice(0, 12)];
  let at = 12;
  let picture = false;
  while (at + 8 <= stop) {
    const name = ascii(bytes, at, 4);
    const size = view.getUint32(at + 4, true);
    const end = at + 8 + size;
    if (end > stop) return null;
    if (WEBP_KEEP.has(name)) {
      // An odd-sized chunk is followed by one byte of padding, which may be missing only
      // at the very end of the file.
      const chunk = new Uint8Array(8 + size + (size & 1));
      chunk.set(bytes.subarray(at, end));
      if (name === "VP8X" && size >= 1) chunk[8] &= ~(WEBP_EXIF | WEBP_XMP);
      parts.push(chunk);
      picture ||= name === "VP8 " || name === "VP8L" || name === "ANMF";
    }
    at = end + (size & 1);
  }
  if (!picture || at < stop) return null;
  const out = join(parts);
  new DataView(out.buffer).setUint32(4, out.length - 8, true);
  return out;
}

// GIF: a header, the size of the canvas with perhaps a palette, then blocks until a `;`.
// A block is a picture (`,`) or an extension (`!` and a number saying which); the data of
// both comes as runs of up to 255 bytes, each with its length in front, ended by a zero.
const [GIF_IMAGE, GIF_EXTENSION, GIF_END] = [0x2c, 0x21, 0x3b];
const [GIF_CONTROL, GIF_TEXT, GIF_APPLICATION] = [0xf9, 0x01, 0xff];
/// Application extensions that change how the picture is shown: how many times it
/// repeats (two names for the same thing), and its colour profile.
const GIF_APPS = new Set(["NETSCAPE2.0", "ANIMEXTS1.0", "ICCRGBG1012"]);

/// The length of a palette, from the byte that announces it.
const palette = (packed: number) => (packed & 0x80 ? 3 * (1 << ((packed & 7) + 1)) : 0);

/// Where a run of length-prefixed data ends, the closing zero included. -1 if the file
/// ends first.
function gifDataEnd(bytes: Uint8Array, at: number): number {
  while (at < bytes.length) {
    const size = bytes[at];
    at += 1 + size;
    if (size === 0) return at;
  }
  return -1;
}

/// A GIF without its comments and without application extensions other than the ones
/// that make it repeat or give its colours (so XMP goes). Every frame, its timing and the
/// looping stay. A file that stops between two blocks without saying it is over, as cut
/// off downloads do, is closed properly.
export function stripGif(bytes: Uint8Array): Uint8Array | null {
  if (sniff(bytes) !== "gif" || bytes.length < 13) return null;
  let at = 13 + palette(bytes[10]);
  if (at > bytes.length) return null;
  const parts = [bytes.subarray(0, at)];
  let pictures = 0;
  while (at < bytes.length && bytes[at] !== GIF_END) {
    const start = at;
    let keep = true;
    if (bytes[at] === GIF_IMAGE) {
      if (at + 10 > bytes.length) return null;
      // The descriptor, its palette, and one byte that sets up the decoder.
      at = gifDataEnd(bytes, at + 10 + palette(bytes[at + 9]) + 1);
      pictures++;
    } else if (bytes[at] === GIF_EXTENSION) {
      if (at + 3 > bytes.length) return null;
      const label = bytes[at + 1];
      keep =
        label === GIF_CONTROL ||
        label === GIF_TEXT ||
        (label === GIF_APPLICATION && bytes[at + 2] === 11 && GIF_APPS.has(ascii(bytes, at + 3, 11)));
      at = gifDataEnd(bytes, at + 2);
    } else {
      return null;
    }
    if (at < 0) return null;
    if (keep) parts.push(bytes.subarray(start, at));
  }
  if (!pictures) return null;
  parts.push(Uint8Array.of(GIF_END));
  return join(parts);
}

/// The file without what is written about the picture, for the kinds that can be cleaned
/// without drawing them again. Null: it could not be followed, and nothing was done.
export function stripMetadata(bytes: Uint8Array, kind: Kind | null = sniff(bytes)): Uint8Array | null {
  if (kind === "png") return stripPng(bytes);
  if (kind === "webp") return stripWebp(bytes);
  if (kind === "gif") return stripGif(bytes);
  return null;
}
