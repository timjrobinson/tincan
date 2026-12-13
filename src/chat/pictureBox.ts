import type { ImageRef } from "../api/types";
import { MAX_IMAGE_EDGE } from "../limits";

/// The largest a picture is drawn in the conversation, and the smallest.
const [MAX_W, MAX_H, MIN_W, MIN_H] = [420, 320, 40, 24];

/// The box a picture gets. Both sides are bounded whatever the sender claimed its size
/// to be: a 1 × 16384 "picture" is a sliver, not a column half a mile tall.
export function pictureBox(image: Pick<ImageRef, "width" | "height">) {
  const side = (n: number) => (Number.isFinite(n) ? Math.min(MAX_IMAGE_EDGE, Math.max(1, Math.round(n))) : 1);
  const [w, h] = [side(image.width), side(image.height)];
  const scale = Math.min(1, MAX_W / w, MAX_H / h);
  return {
    width: Math.max(MIN_W, Math.round(w * scale)),
    height: Math.max(MIN_H, Math.round(h * scale)),
  };
}
