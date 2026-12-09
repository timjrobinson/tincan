// Pictures in chat: getting one ready to send, and loading the ones others sent.

import { useEffect, useState } from "react";
import { invoke } from "./api";

/// Mirrors MAX_IMAGE_BYTES in the core.
const MAX_BYTES = 8 * 1024 * 1024;
const MAX_EDGE = 2560;
const SENDABLE = ["image/png", "image/jpeg", "image/gif", "image/webp"];

export type Outgoing = { data: string; width: number; height: number; preview: string };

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
    if (!SENDABLE.includes(file.type) || file.size > MAX_BYTES) {
      if (file.type === "image/gif") throw new Error("That GIF is too large (8 MB at most)");
      const scale = Math.min(1, MAX_EDGE / Math.max(width, height));
      width = Math.max(1, Math.round(width * scale));
      height = Math.max(1, Math.round(height * scale));
      const canvas = document.createElement("canvas");
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext("2d");
      if (!ctx) throw new Error("Could not prepare the image");
      // JPEG has no transparency: put white behind it rather than black.
      ctx.fillStyle = "#fff";
      ctx.fillRect(0, 0, width, height);
      ctx.drawImage(img, 0, 0, width, height);
      const redrawn = await new Promise<Blob | null>((done) => canvas.toBlob(done, "image/jpeg", 0.85));
      if (!redrawn || redrawn.size > MAX_BYTES) throw new Error("That image is too large");
      blob = redrawn;
    }
    return { data: await toBase64(blob), width, height, preview };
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
      () => current && setFailed(true),
    );
    return () => {
      current = false;
    };
  }, [room, hash, available]);
  return { url, failed };
}
