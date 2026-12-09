// Pictures in chat: getting one ready to send, and loading the ones others sent.

import { useEffect, useState } from "react";
import { invoke } from "./api";
import { imageGone } from "./store";

/// Mirrors MAX_IMAGE_BYTES in the core.
const MAX_BYTES = 8 * 1024 * 1024;
const MAX_EDGE = 2560;
/// A picture with more pixels than this is scaled down before it goes: nobody reading a chat
/// needs a full camera frame, and everyone in the room would have to fetch it.
const MAX_PIXELS = 16_000_000;
/// The preview sent along with a picture. Mirrors MAX_THUMB_BYTES in the core.
const THUMB_EDGE = 96;
const THUMB_BYTES = 12 * 1024;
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
    if (blob && blob.size <= THUMB_BYTES) return toBase64(blob);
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

/// Reads a picked, pasted or dropped file. One the other end could not show, or that is too
/// big, is redrawn as a JPEG no larger than 2560 pixels a side.
export async function prepareImage(file: Blob): Promise<Outgoing> {
  const preview = URL.createObjectURL(file);
  try {
    const img = await decode(preview);
    let { naturalWidth: width, naturalHeight: height } = img;
    if (!width || !height) throw new Error("That file could not be read as an image");
    let blob = file;
    const thumb = await makeThumb(img, width, height);
    if (!SENDABLE.includes(file.type) || file.size > MAX_BYTES || width * height > MAX_PIXELS) {
      if (file.type === "image/gif") throw new Error("That GIF is too large (8 MB at most)");
      const scale = Math.min(1, MAX_EDGE / Math.max(width, height));
      width = Math.max(1, Math.round(width * scale));
      height = Math.max(1, Math.round(height * scale));
      const redrawn = await draw(img, width, height, 0.85);
      if (!redrawn || redrawn.size > MAX_BYTES) throw new Error("That image is too large");
      blob = redrawn;
    }
    return { data: await toBase64(blob), width, height, preview, thumb };
  } catch (err) {
    URL.revokeObjectURL(preview);
    throw err;
  }
}

// Images that have been loaded, newest last. The oldest are let go past a limit; one still
// on screen stays drawn, and is loaded again if it is ever needed afresh.
const cache = new Map<string, Promise<string>>();
const KEEP = 60;

function load(room: string, hash: string): Promise<string> {
  let url = cache.get(hash);
  if (url) {
    cache.delete(hash);
    cache.set(hash, url);
    return url;
  }
  url = invoke<{ mime: string; data: string }>("get_image", { room, hash }).then(({ mime, data }) => {
    const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    return URL.createObjectURL(new Blob([bytes], { type: mime }));
  });
  cache.set(hash, url);
  url.catch(() => cache.delete(hash));
  if (cache.size > KEEP) {
    const [oldest, gone] = cache.entries().next().value!;
    cache.delete(oldest);
    void gone.then((u) => URL.revokeObjectURL(u)).catch(() => {});
  }
  return url;
}

/// The address of an image to put in an `<img>`, once it is here and has been read.
export function useImage(room: string, hash: string, available: boolean) {
  const [url, setUrl] = useState<string>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    setUrl(undefined);
    setFailed(false);
    if (!available) return;
    let current = true;
    load(room, hash).then(
      (u) => current && setUrl(u),
      (err) => {
        // Cleared out to make room since the message was loaded: offer to fetch it again.
        if (/not arrived/.test(String(err))) imageGone(room, hash);
        else if (current) setFailed(true);
      },
    );
    return () => {
      current = false;
    };
  }, [room, hash, available]);
  return { url, failed };
}
