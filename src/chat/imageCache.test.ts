import { expect, test } from "vitest";
import { createImageCache } from "./imageCache";

function setup(keep = 2) {
  const fetched: string[] = [];
  const revoked: string[] = [];
  let fail = false;
  const cache = createImageCache({
    fetch: async (_room, hash) => {
      fetched.push(hash);
      if (fail) throw new Error("gone");
      return { mime: "image/png", data: hash };
    },
    toUrl: (_mime, data) => `blob:${data}`,
    revoke: (url) => void revoked.push(url),
    keep,
  });
  return { cache, fetched, revoked, failing: (now: boolean) => (fail = now) };
}

test("a picture in use is never let go of, however many come after it", async () => {
  const { cache, revoked } = setup(2);
  const first = cache.acquire("r", "first");
  expect(await first.url).toBe("blob:first");
  for (let i = 0; i < 70; i++) {
    const lease = cache.acquire("r", `p${i}`);
    await lease.url;
    lease.release();
  }
  expect(revoked).not.toContain("blob:first");
  expect(cache.peek("first")).toBe("blob:first");
  // Only the newest few unused ones are kept.
  expect(revoked.length).toBe(68);
  first.release();
  expect(revoked).toContain("blob:first");
});

test("two users share one read, and it stays until both are done", async () => {
  const { cache, fetched, revoked } = setup(0);
  const a = cache.acquire("r", "h");
  const b = cache.acquire("r", "h");
  expect(await a.url).toBe(await b.url);
  expect(fetched).toEqual(["h"]);
  a.release();
  a.release();
  expect(revoked).toEqual([]);
  b.release();
  expect(revoked).toEqual(["blob:h"]);
});

test("a picture given up before it was read is let go of once it has been", async () => {
  const { cache, revoked } = setup(0);
  const lease = cache.acquire("r", "h");
  lease.release();
  await lease.url;
  expect(revoked).toEqual(["blob:h"]);
  expect(cache.size()).toBe(0);
});

test("a failed read is not remembered", async () => {
  const { cache, fetched, failing } = setup();
  failing(true);
  const bad = cache.acquire("r", "h");
  await expect(bad.url).rejects.toThrow("gone");
  bad.release();
  failing(false);
  const good = cache.acquire("r", "h");
  expect(await good.url).toBe("blob:h");
  expect(fetched).toEqual(["h", "h"]);
});
