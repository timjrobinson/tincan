import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { fingerprint, KeyArt } from "./KeyArt";
import pins from "./KeyArt.pins.json";

// The markup in KeyArt.pins.json was produced by the drawing code as it stood when the
// picture was frozen. See the note at the top of KeyArt.tsx before touching either.
test("the key picture is drawn exactly as it always was", () => {
  for (const [id, markup] of Object.entries(pins)) {
    expect(renderToStaticMarkup(<KeyArt id={id} size={96} />)).toBe(markup);
  }
});

test("different keys give different pictures", () => {
  const drawn = new Set(Object.keys(pins).map((id) => renderToStaticMarkup(<KeyArt id={id} />)));
  expect(drawn.size).toBe(Object.keys(pins).length);
});

test("fingerprint shows both ends of the key", () => {
  expect(fingerprint("0123456789abcdef".repeat(4))).toBe("0123 4567 89ab … 89ab cdef");
});
