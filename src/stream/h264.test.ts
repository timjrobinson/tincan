import { expect, test } from "vitest";
import { codecOf, parseFrame } from "./h264";

test("reads the codec name from the SPS", () => {
  // Start code, NAL type 7, then profile 0x64 (high), constraints 0x00, level 0x2a (4.2).
  const sps = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2a, 0xac];
  expect(codecOf(Uint8Array.from(sps))).toBe("avc1.64002a");
  // Behind another NAL unit (an access unit delimiter).
  expect(codecOf(Uint8Array.from([0, 0, 1, 0x09, 0xf0, ...sps]))).toBe("avc1.64002a");
  expect(codecOf(Uint8Array.from([0, 0, 0, 1, 0x65, 1, 2, 3, 4]))).toBeNull();
  expect(codecOf(new Uint8Array(0))).toBeNull();
});

test("takes a frame apart", () => {
  const bytes = new Uint8Array(12);
  const view = new DataView(bytes.buffer);
  view.setUint8(0, 1);
  view.setBigUint64(1, 1234567n, true);
  bytes.set([9, 8, 7], 9);
  expect(parseFrame(bytes.buffer)).toEqual({ key: true, timestamp: 1234567, data: Uint8Array.from([9, 8, 7]) });
  expect(parseFrame(new ArrayBuffer(9))).toBeNull();
});
