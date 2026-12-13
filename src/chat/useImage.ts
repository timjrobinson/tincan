import { useEffect, useState } from "react";
import { errorCode, invoke } from "../api/core";
import { imageGone } from "../state";
import { createImageCache } from "./imageCache";

const cache = createImageCache({
  fetch: (room, hash) => invoke<{ mime: string; data: string }>("get_image", { room, hash }),
  toUrl(mime, data) {
    const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    return URL.createObjectURL(new Blob([bytes], { type: mime }));
  },
  revoke: (url) => URL.revokeObjectURL(url),
  keep: 60,
});

/// The address of an image to put in an `<img>`, once it is here and has been read. Held
/// for as long as the component wants it (`wanted`) and stays mounted.
export function useImage(room: string, hash: string, wanted: boolean) {
  const [loaded, setLoaded] = useState<{ hash: string; url: string } | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!wanted) return;
    let current = true;
    const lease = cache.acquire(room, hash);
    lease.url.then(
      (url) => current && setLoaded({ hash, url }),
      (err) => {
        // It was here when the message was loaded and is not now (cleared out to make
        // room, or lost with a restored backup): offer to fetch it again.
        if (errorCode(err) === "not_here") imageGone(room, hash);
        else if (current) setFailed(hash);
      },
    );
    return () => {
      current = false;
      lease.release();
      setLoaded(null);
    };
  }, [room, hash, wanted, attempt]);
  // Already read, a moment ago: no flash of the placeholder on the way back to it.
  const url = !wanted ? undefined : loaded?.hash === hash ? loaded.url : (cache.peek(hash) ?? undefined);
  const retry = () => {
    setFailed(null);
    setAttempt((n) => n + 1);
  };
  return { url, failed: failed === hash, retry };
}
