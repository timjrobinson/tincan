import { expect, test } from "vitest";
import { isLong, linkify, LONG_CHARS, shorten, tidy } from "./linkify";

test("finds links and leaves the sentence's punctuation out of them", () => {
  expect(linkify("see https://example.com/a, then (https://example.com/b).")).toEqual([
    { text: "see " },
    { text: "https://example.com/a", url: "https://example.com/a" },
    { text: ", then (" },
    { text: "https://example.com/b", url: "https://example.com/b" },
    { text: ")." },
  ]);
});

test("keeps a closing bracket the address itself opened", () => {
  const url = "https://en.wikipedia.org/wiki/Tin_can_(telephone)";
  expect(linkify(`${url}.`)).toEqual([{ text: url, url }, { text: "." }]);
});

test("only http and https, and only with something after the slashes", () => {
  expect(linkify("javascript:alert(1) file:///etc/passwd ftp://x http://")).toEqual([
    { text: "javascript:alert(1) file:///etc/passwd ftp://x http://" },
  ]);
  expect(linkify("plain")).toEqual([{ text: "plain" }]);
  expect(linkify("")).toEqual([]);
});

test("a long message is cut, but a link the cut falls in still goes where it went", () => {
  const url = `https://example.com/${"x".repeat(200)}/real-target`;
  const text = `${"a".repeat(LONG_CHARS - 50)} ${url} and more`;
  expect(isLong(text)).toBe(true);
  const parts = shorten(linkify(text));
  const link = parts.find((p) => p.url)!;
  // What it says is shortened; where it goes is not.
  expect(link.url).toBe(url);
  expect(link.text.length).toBeLessThan(url.length);
  expect(parts.at(-1)).toEqual({ text: "…" });
  expect(parts.map((p) => p.text).join("").length).toBe(LONG_CHARS + 1);
});

test("many lines are cut by lines", () => {
  const text = Array.from({ length: 40 }, (_, i) => `line ${i}`).join("\n");
  expect(isLong(text)).toBe(true);
  const shown = shorten(linkify(text)).map((p) => p.text).join("");
  expect(shown.split("\n").length).toBe(24);
  expect(isLong("short")).toBe(false);
});

test("marks piled on a letter are thinned out", () => {
  const zalgo = "e" + "́".repeat(40);
  expect(tidy(zalgo)).toBe("e" + "́".repeat(3));
  expect(tidy("café")).toBe("café");
});
