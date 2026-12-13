import { expect, test } from "vitest";
import { pictureBox } from "./pictureBox";

test("an ordinary picture keeps its shape within the limits", () => {
  expect(pictureBox({ width: 800, height: 600 })).toEqual({ width: 420, height: 315 });
  expect(pictureBox({ width: 100, height: 80 })).toEqual({ width: 100, height: 80 });
});

test("no claimed size makes a box taller or wider than the limits", () => {
  for (const size of [
    { width: 1, height: 16384 },
    { width: 16384, height: 1 },
    { width: 0, height: 0 },
    { width: 4294967295, height: 4294967295 },
    { width: NaN, height: Infinity },
    { width: -5, height: 10 },
  ]) {
    const box = pictureBox(size);
    expect(box.width).toBeGreaterThanOrEqual(40);
    expect(box.width).toBeLessThanOrEqual(420);
    expect(box.height).toBeGreaterThanOrEqual(24);
    expect(box.height).toBeLessThanOrEqual(320);
  }
});
