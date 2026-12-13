// Getting a picture ready to send.

import { MAX_IMAGE_BYTES, MAX_THUMB_BYTES, SCALE_ABOVE_PIXELS, SCALED_EDGE, THUMB_EDGE } from "../limits";

const SENDABLE = ["image/png", "image/jpeg", "image/gif", "image/webp"];

export type Outgoing = {
  data: string;
  width: number;
  height: number;
  preview: string;
  /// A tiny JPEG of it in base64, or empty.
  thumb: string;
};

function draw(img: HTMLImageElement, width: number, height: number, quality: number) {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d");
  if (!ctx) return Promise.resolve<Blob | null>(null);
  // JPEG has no transparency: put white behind it rather than black.
  ctx.fillStyle = "#fff";
  ctx.fillRect(0, 0, width, height);
  ctx.drawImage(img, 0, 0, width, height);
  return new Promise<Blob | null>((done) => canvas.toBlob(done, "image/jpeg", quality));
}

/// What the others see where the picture will be, before (or instead of) fetching it.
async function makeThumb(img: HTMLImageElement, width: number, height: number) {
  const scale = Math.min(1, THUMB_EDGE / Math.max(width, height));
  const [w, h] = [Math.max(1, Math.round(width * scale)), Math.max(1, Math.round(height * scale))];
  for (const quality of [0.6, 0.3]) {
    const blob = await draw(img, w, h, quality).catch(() => null);
    if (blob && blob.size <= MAX_THUMB_BYTES) return toBase64(blob);
  }
  return "";
}

function decode(url: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("That file could not be read as an image"));
    img.src = url;
  });
}

async function toBase64(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

/// Reads a picked, pasted or dropped file.
///
/// What goes out is the file as it is, except:
/// - a JPEG is always redrawn, at its own size. Photos carry where and with what they were
///   taken, and a redrawn one carries nothing but the picture (turned the right way up);
/// - one the other end could not show, or that is too big, is redrawn as a JPEG no larger
///   than 2560 pixels a side.
/// PNG, WebP and GIF files within the limits go untouched, with whatever is written in them.
export async function prepareImage(file: Blob): Promise<Outgoing> {
  const preview = URL.createObjectURL(file);
  try {
    const img = await decode(preview);
    let { naturalWidth: width, naturalHeight: height } = img;
    if (!width || !height) throw new Error("That file could not be read as an image");
    let blob = file;
    const thumb = await makeThumb(img, width, height);
    const tooMuch =
      !SENDABLE.includes(file.type) || file.size > MAX_IMAGE_BYTES || width * height > SCALE_ABOVE_PIXELS;
    if (tooMuch && file.type === "image/gif") throw new Error("That GIF is too large (8 MB at most)");
    let redrawn: Blob | null = null;
    if (!tooMuch && file.type === "image/jpeg") {
      redrawn = await draw(img, width, height, 0.92);
    }
    if (tooMuch || (redrawn && redrawn.size > MAX_IMAGE_BYTES)) {
      const scale = Math.min(1, SCALED_EDGE / Math.max(width, height));
      width = Math.max(1, Math.round(width * scale));
      height = Math.max(1, Math.round(height * scale));
      redrawn = await draw(img, width, height, 0.85);
      if (!redrawn || redrawn.size > MAX_IMAGE_BYTES) throw new Error("That image is too large");
    }
    if (file.type === "image/jpeg" && !redrawn) throw new Error("That image could not be prepared");
    if (redrawn) blob = redrawn;
    return { data: await toBase64(blob), width, height, preview, thumb };
  } catch (err) {
    URL.revokeObjectURL(preview);
    throw err;
  }
}
