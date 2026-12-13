// The little of H.264 and of the shell's framing that the player has to read. Pure.

/// The codec name a decoder is set up with, read from the stream's own parameters (the
/// first NAL unit of type 7, the SPS, in a key frame): profile, constraints and level.
export function codecOf(data: Uint8Array): string | null {
  for (let i = 0; i + 7 < data.length && i < 4096; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) {
      const hex = (n: number) => n.toString(16).padStart(2, "0");
      return `avc1.${hex(data[i + 4])}${hex(data[i + 5])}${hex(data[i + 6])}`;
    }
  }
  return null;
}

export type Frame = { key: boolean; timestamp: number; data: Uint8Array };

/// One frame as `stream_watch` hands it over: a byte of flags (1: key frame), eight of
/// timestamp (microseconds, little endian), then H.264 in Annex B form.
export function parseFrame(buffer: ArrayBuffer): Frame | null {
  if (buffer.byteLength < 10) return null;
  const view = new DataView(buffer);
  return {
    key: (view.getUint8(0) & 1) === 1,
    timestamp: Number(view.getBigUint64(1, true)),
    data: new Uint8Array(buffer, 9),
  };
}
