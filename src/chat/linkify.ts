// Turning what someone typed into what is shown: marks piled on a letter thinned out,
// web addresses found, and a very long message cut short. Pure, and in that order: links
// are found in the whole text first, so cutting it short can shorten what a link *says*
// but never where it *goes*.

export type Part = { text: string; url?: string };

/// A message long enough to push everything else off the screen is shown cut short.
export const LONG_CHARS = 1500;
export const LONG_LINES = 24;

/// Marks piled on one letter, the way text is made to spill over the lines around it.
export const tidy = (text: string) => text.replace(/(\p{M}{3})\p{M}+/gu, "$1");

const CLOSERS: Record<string, string> = { ")": "(", "]": "[", "}": "{" };

function count(text: string, ch: string) {
  let n = 0;
  for (const c of text) if (c === ch) n++;
  return n;
}

/// Punctuation right after a link is almost always the sentence's, not the link's. A
/// closing bracket stays if the address opened one, as in a Wikipedia title.
function trimUrl(url: string): string {
  for (;;) {
    const last = url.at(-1)!;
    if (".,;:!?'\"".includes(last)) url = url.slice(0, -1);
    else if (last in CLOSERS && count(url, last) > count(url, CLOSERS[last])) url = url.slice(0, -1);
    else return url;
  }
}

export function linkify(text: string): Part[] {
  const out: Part[] = [];
  let last = 0;
  for (const match of text.matchAll(/https?:\/\/[^\s<>"']+/gi)) {
    const url = trimUrl(match[0]);
    // Nothing after the slashes is not an address.
    if (!/^https?:\/\/[^/]/i.test(url)) continue;
    const start = match.index;
    if (start > last) out.push({ text: text.slice(last, start) });
    out.push({ text: url, url });
    last = start + url.length;
  }
  if (last < text.length) out.push({ text: text.slice(last) });
  return out;
}

export const isLong = (text: string) => text.length > LONG_CHARS || text.split("\n").length > LONG_LINES;

/// The start of a long message. A link that the cut falls inside keeps its whole address.
export function shorten(parts: Part[]): Part[] {
  const whole = parts.map((p) => p.text).join("");
  const end = whole.split("\n").slice(0, LONG_LINES).join("\n").slice(0, LONG_CHARS).trimEnd().length;
  const out: Part[] = [];
  let at = 0;
  for (const part of parts) {
    if (at >= end) break;
    const text = part.text.slice(0, end - at);
    out.push(part.url ? { text, url: part.url } : { text });
    at += part.text.length;
  }
  out.push({ text: "…" });
  return out;
}
