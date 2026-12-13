// Files made by hand, chunk by chunk, with and without things written in them: the
// cleaned file must be, byte for byte, the one that never had them.

import { crc32, deflateSync } from "node:zlib";
import { expect, test } from "vitest";
import { sniff, stripGif, stripMetadata, stripPng, stripWebp } from "./strip";

const text = (s: string) => Uint8Array.from(s, (c) => c.charCodeAt(0));
const cat = (...parts: (Uint8Array | number[])[]) => Uint8Array.from(parts.flatMap((p) => Array.from(p)));
const be32 = (n: number) => [n >>> 24, (n >>> 16) & 255, (n >>> 8) & 255, n & 255];
const le32 = (n: number) => be32(n).reverse();
const SECRET = "52.5200N 13.4050E";
const holds = (bytes: Uint8Array, s: string) => String.fromCharCode(...bytes).includes(s);

// PNG

const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
function chunk(type: string, data: Uint8Array | number[] = []) {
  const body = cat(text(type), data);
  return cat(be32(data.length), body, be32(crc32(body)));
}
// One pixel, red and half see-through.
const IHDR = chunk("IHDR", [...be32(1), ...be32(1), 8, 6, 0, 0, 0]);
const IDAT = chunk("IDAT", deflateSync(Uint8Array.of(0, 255, 0, 0, 128)));
const IEND = chunk("IEND");
const plainPng = cat(PNG, IHDR, chunk("gAMA", be32(45455)), chunk("pHYs", [...be32(2835), ...be32(2835), 1]), IDAT, IEND);

test("a PNG loses its text, EXIF, date and unknown notes and nothing else", () => {
  const noisy = cat(
    PNG,
    IHDR,
    chunk("gAMA", be32(45455)),
    chunk("tEXt", text(`Comment\0${SECRET}`)),
    chunk("pHYs", [...be32(2835), ...be32(2835), 1]),
    chunk("zTXt", text(`Author\0\0${SECRET}`)),
    chunk("iTXt", text(`XML:com.adobe.xmp\0\0\0\0\0${SECRET}`)),
    chunk("eXIf", text(`MM\0*${SECRET}`)),
    chunk("tIME", [7, 234, 12, 14, 9, 30, 0]),
    chunk("prVt", text(SECRET)),
    IDAT,
    chunk("tEXt", text(`Software\0${SECRET}`)),
    IEND,
    text(SECRET),
  );
  expect(holds(noisy, SECRET)).toBe(true);
  expect(stripPng(noisy)).toEqual(plainPng);
  expect(stripPng(plainPng)).toEqual(plainPng);
});

test("an animated PNG keeps its frames and a paletted one its transparency", () => {
  const frames = cat(
    PNG,
    IHDR,
    chunk("acTL", [...be32(2), ...be32(0)]),
    chunk("fcTL", new Array(26).fill(0)),
    IDAT,
    chunk("fcTL", new Array(26).fill(1)),
    chunk("fdAT", [...be32(2), 1, 2, 3]),
    IEND,
  );
  expect(stripPng(frames)).toEqual(frames);
  const paletted = cat(PNG, IHDR, chunk("PLTE", [255, 0, 0]), chunk("tRNS", [128]), chunk("iCCP", text("p\0\0x")), IDAT, IEND);
  expect(stripPng(paletted)).toEqual(paletted);
});

test("a PNG that does not reach its end is not guessed at", () => {
  const noisy = cat(PNG, IHDR, chunk("tEXt", text(`Comment\0${SECRET}`)), IDAT, IEND);
  for (let cut = 0; cut < noisy.length; cut++) expect(stripPng(noisy.subarray(0, cut))).toBeNull();
  const lying = noisy.slice();
  lying.set(be32(0x7fffffff), 8 + IHDR.length);
  expect(stripPng(lying)).toBeNull();
  expect(stripPng(cat(PNG, IHDR, IDAT))).toBeNull();
});

// WebP

function riff(...chunks: Uint8Array[]) {
  const body = cat(text("WEBP"), ...chunks);
  return cat(text("RIFF"), le32(body.length), body);
}
function wchunk(name: string, data: Uint8Array | number[]) {
  return cat(text(name), le32(data.length), data, data.length & 1 ? [0] : []);
}
// The smallest lossless picture there is: one see-through pixel.
const VP8L = wchunk("VP8L", [0x2f, 0, 0, 0, 0x10, 0x07, 0x10, 0x11, 0x11, 0x88, 0x88, 0xfe, 0x07, 0]);
const vp8x = (flags: number) => wchunk("VP8X", [flags, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
const [ICC, ALPHA, EXIF, XMP, ANIMATED] = [0x20, 0x10, 0x08, 0x04, 0x02];

test("a WebP loses its EXIF and XMP, and its header stops announcing them", () => {
  const noisy = riff(
    vp8x(ICC | ALPHA | EXIF | XMP),
    wchunk("ICCP", [1, 2, 3]),
    VP8L,
    wchunk("EXIF", text(SECRET)),
    wchunk("XMP ", text(`<x>${SECRET}</x>`)),
    wchunk("mine", text(SECRET)),
  );
  const clean = riff(vp8x(ICC | ALPHA), wchunk("ICCP", [1, 2, 3]), VP8L);
  expect(stripWebp(noisy)).toEqual(clean);
  expect(stripWebp(clean)).toEqual(clean);
  // The plain form, with no header of extras at all, has nothing to lose.
  expect(stripWebp(riff(VP8L))).toEqual(riff(VP8L));
});

test("an animated WebP keeps every frame", () => {
  const frame = (n: number) => wchunk("ANMF", cat(new Array(16).fill(n), wchunk("ALPH", [n]), VP8L));
  const anim = wchunk("ANIM", [0, 0, 0, 0, 0, 0]);
  const noisy = riff(vp8x(ANIMATED | ALPHA | XMP), anim, frame(1), frame(2), wchunk("XMP ", text(SECRET)));
  expect(stripWebp(noisy)).toEqual(riff(vp8x(ANIMATED | ALPHA), anim, frame(1), frame(2)));
});

test("a WebP whose last chunk lacks its padding byte, or that carries more than it says, is still cleaned", () => {
  const clean = riff(vp8x(0), VP8L);
  const noisy = riff(vp8x(EXIF), VP8L, wchunk("EXIF", text("odd")));
  expect(noisy.length % 2).toBe(0);
  expect(stripWebp(noisy.subarray(0, noisy.length - 1))).toEqual(clean);
  expect(stripWebp(cat(noisy, text(SECRET)))).toEqual(clean);
});

test("a WebP that is cut short or has no picture is not guessed at", () => {
  const noisy = riff(vp8x(EXIF), wchunk("EXIF", text(SECRET)), VP8L);
  for (let cut = 0; cut < noisy.length - 1; cut++) expect(stripWebp(noisy.subarray(0, cut))).toBeNull();
  expect(stripWebp(riff(vp8x(EXIF), wchunk("EXIF", text(SECRET))))).toBeNull();
});

// GIF

const sub = (data: Uint8Array | number[]) => {
  const out: number[] = [];
  for (let i = 0; i < data.length; i += 255) out.push(Math.min(255, data.length - i), ...data.slice(i, i + 255));
  return [...out, 0];
};
const GIF_HEAD = cat(text("GIF89a"), [1, 0, 1, 0, 0x80, 0, 0], [0, 0, 0, 255, 255, 255]);
const control = (delay: number) => [0x21, 0xf9, 4, 0, delay, 0, 0, 0];
const picture = [0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0];
// One with its own palette of two colours.
const pictureWithPalette = [0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0x80, 9, 9, 9, 8, 8, 8, 2, 2, 0x44, 1, 0];
const app = (name: string, data: Uint8Array | number[]) => cat([0x21, 0xff, 11], text(name), sub(data));
const loop = app("NETSCAPE2.0", [1, 0, 0]);
const comment = (s: string) => cat([0x21, 0xfe], sub(text(s)));

test("an animated GIF loses comments and XMP and keeps its frames, timing and looping", () => {
  const noisy = cat(
    GIF_HEAD,
    loop,
    comment(SECRET),
    app("XMP DataXMP", text(`<x>${SECRET.repeat(40)}</x>`)),
    control(10),
    picture,
    comment("made with something"),
    control(20),
    pictureWithPalette,
    app("ICCRGBG1012", [1, 2, 3]),
    [0x21, 0x77, ...sub(text(SECRET))],
    [0x3b],
    text(SECRET),
  );
  const clean = cat(GIF_HEAD, loop, control(10), picture, control(20), pictureWithPalette, app("ICCRGBG1012", [1, 2, 3]), [0x3b]);
  expect(holds(noisy, SECRET)).toBe(true);
  expect(stripGif(noisy)).toEqual(clean);
  expect(stripGif(clean)).toEqual(clean);
});

test("a GIF that stops between blocks is closed; one cut inside a block is left alone", () => {
  const whole = cat(GIF_HEAD, comment(SECRET), control(10), picture, [0x3b]);
  const clean = cat(GIF_HEAD, control(10), picture, [0x3b]);
  expect(stripGif(whole.subarray(0, whole.length - 1))).toEqual(clean);
  for (let cut = 0; cut < whole.length - 1; cut++) {
    const out = stripGif(whole.subarray(0, cut));
    if (out) expect(holds(out, SECRET)).toBe(false);
    // Nothing that still has its picture missing counts as a picture.
    if (cut < whole.length - 2) expect(out).toBeNull();
  }
  expect(stripGif(cat(GIF_HEAD, [0x99, 1, 2, 3], [0x3b]))).toBeNull();
});

// All of them

test("files are told apart by how they begin, and noise is never followed", () => {
  expect(sniff(plainPng)).toBe("png");
  expect(sniff(riff(VP8L))).toBe("webp");
  expect(sniff(GIF_HEAD)).toBe("gif");
  expect(sniff(Uint8Array.of(0xff, 0xd8, 0xff, 0xe1))).toBe("jpeg");
  expect(sniff(text("RIFF\0\0\0\0WAVE"))).toBeNull();
  expect(sniff(new Uint8Array(0))).toBeNull();
  expect(stripMetadata(Uint8Array.of(0xff, 0xd8, 0xff, 0xe1))).toBeNull();
  // Whatever comes after a true beginning: an answer or null, never an exception, and
  // never longer than what went in.
  let seed = 7;
  const random = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) & 255;
  for (const head of [cat(PNG), text("RIFF\x40\0\0\0WEBP"), GIF_HEAD]) {
    for (let round = 0; round < 300; round++) {
      const noise = cat(head, Array.from({ length: round % 97 }, random));
      const out = stripMetadata(noise);
      if (out) expect(out.length).toBeLessThanOrEqual(noise.length + 1);
    }
  }
});
