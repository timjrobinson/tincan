// Pictures that have been read from the core, as addresses an `<img>` can show. No React.
//
// Each address holds the picture's bytes in memory until it is revoked, so they are let
// go of: but only ones nobody is using. Whoever shows a picture takes a lease on it and
// gives it back when done; up to `keep` pictures without a lease stay ready for coming
// back to, oldest let go first.

export type ImageSource = {
  /// Reads a picture from the core.
  fetch(room: string, hash: string): Promise<{ mime: string; data: string }>;
  toUrl(mime: string, base64: string): string;
  revoke(url: string): void;
  keep: number;
};

export type Lease = { url: Promise<string>; release(): void };

type Entry = { promise: Promise<string>; url: string | null; leases: number };

export function createImageCache(source: ImageSource) {
  // Newest last. Keyed by hash alone: the same bytes are the same picture in any chatroom.
  const entries = new Map<string, Entry>();

  function evict() {
    let spare = [...entries.values()].filter((e) => e.leases === 0 && e.url !== null).length;
    for (const [hash, entry] of entries) {
      if (spare <= source.keep) break;
      if (entry.leases > 0 || entry.url === null) continue;
      entries.delete(hash);
      source.revoke(entry.url);
      spare--;
    }
  }

  return {
    /// The address if the picture is already read, without waiting.
    peek: (hash: string) => entries.get(hash)?.url ?? null,

    acquire(room: string, hash: string): Lease {
      let entry = entries.get(hash);
      if (entry) {
        entries.delete(hash);
      } else {
        const made: Entry = {
          leases: 0,
          url: null,
          promise: source.fetch(room, hash).then(({ mime, data }) => {
            made.url = source.toUrl(mime, data);
            // Everyone who wanted it gave up while it was being read.
            evict();
            return made.url;
          }),
        };
        made.promise.catch(() => {
          if (entries.get(hash) === made) entries.delete(hash);
        });
        entry = made;
      }
      entries.set(hash, entry);
      entry.leases++;
      const held = entry;
      let released = false;
      return {
        url: held.promise,
        release() {
          if (released) return;
          released = true;
          held.leases--;
          evict();
        },
      };
    },

    size: () => entries.size,
  };
}
