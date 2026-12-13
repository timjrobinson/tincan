import { expect, test } from "vitest";
import { ApiError, errorCode, errorText, toApiError } from "./api/core";
import { clip } from "./limits";
import { createPrefs } from "./state/prefs";
import { createStore, shallowEqual } from "./state/store";
import { inRoom, noted, read, unseen, withoutRoom } from "./state/unread";
import { formatBytes, initials, namesIn, shortId } from "./ui/format";

test("errors from either transport become one kind", () => {
  expect(toApiError({ code: "locked", message: "Tincan is locked" })).toMatchObject({
    code: "locked",
    message: "Tincan is locked",
  });
  // The dev server's body.
  expect(toApiError({ error: "not here yet", code: "not_here" }).code).toBe("not_here");
  expect(toApiError("plain string")).toMatchObject({ code: "error", message: "plain string" });
  expect(toApiError(new TypeError("fetch failed"))).toMatchObject({ code: "error", message: "fetch failed" });
  const own = new ApiError("x", "bad_password");
  expect(toApiError(own)).toBe(own);
  expect(errorText({ message: "m" })).toBe("m");
  expect(errorCode(null)).toBe("error");
});

test("text is cut by characters, not UTF-16 units", () => {
  expect(clip("abc", 5)).toBe("abc");
  expect(clip("abcdef", 3)).toBe("abc");
  // Each of these is one character and two units.
  expect(clip("😀😀😀😀", 3)).toBe("😀😀😀");
  expect(clip("a😀b", 2)).toBe("a😀");
});

test("shallow equality", () => {
  expect(shallowEqual([1, 2], [1, 2])).toBe(true);
  expect(shallowEqual([1, 2], [1, 3])).toBe(false);
  expect(shallowEqual([1], [1, 2])).toBe(false);
  expect(shallowEqual({ a: 1, b: "x" }, { a: 1, b: "x" })).toBe(true);
  expect(shallowEqual({ a: 1 }, { b: 1 })).toBe(false);
  expect(shallowEqual([], {})).toBe(false);
  expect(shallowEqual(null, {})).toBe(false);
  expect(shallowEqual("a", "a")).toBe(true);
});

test("the store tells its listeners, until they leave", () => {
  const store = createStore({ n: 0 });
  let heard = 0;
  const off = store.subscribe(() => heard++);
  store.set({ n: 1 });
  off();
  store.set({ n: 2 });
  expect(heard).toBe(1);
  expect(store.get().n).toBe(2);
});

test("read marks only move forward, except for a message that arrived unseen", () => {
  expect(noted({ k: 5 }, "k", 4)).toBeNull();
  expect(noted({ k: 5 }, "k", 6)).toEqual({ k: 6 });
  expect(noted({}, "k", undefined)).toBeNull();
  expect(read({ k: 5 }, "k", 5)).toBeNull();
  expect(read({ k: 5 }, "k", 9)).toEqual({ k: 9 });
  expect(unseen({ k: 5 }, "k", 9)).toBeNull();
  expect(unseen({ k: 5 }, "k", 3)).toEqual({ k: 2 });
  expect(inRoom("ab:1", "a")).toBe(false);
  expect(withoutRoom({ "a:1": 1, "ab:1": 2 }, "a")).toEqual({ "ab:1": 2 });
});

test("preferences survive storage that throws", () => {
  const prefs = createPrefs({
    getItem() {
      throw new Error("denied");
    },
    setItem() {
      throw new Error("full");
    },
  });
  expect(prefs.room()).toBeNull();
  expect(prefs.channels()).toEqual({});
  expect(prefs.theme()).toBe("dark");
  prefs.setRoom("r");
  prefs.setLastRead({ k: 1 });
  expect(createPrefs(null).lastRead()).toEqual({});
});

test("names and sizes in words", () => {
  expect(shortId("0123456789abcdef")).toBe("012345…cdef");
  expect(initials("ada lovelace")).toBe("AL");
  expect(initials("  ")).toBe("?");
  expect(formatBytes(500)).toBe("1 KB");
  expect(formatBytes(3 * 1024 * 1024)).toBe("3.0 MB");
  const nameOf = namesIn({ members: [{ id: "aaaaaaaaaaaaaaaa", name: "Ada" } as never] });
  expect(nameOf("aaaaaaaaaaaaaaaa")).toBe("Ada");
  expect(nameOf("bbbbbbbbbbbbbbbb")).toBe("bbbbbb…bbbb");
});
