import { useEffect, useRef, useState } from "react";
import type { ImageRef } from "../api/types";
import { fetchImage } from "../state";
import { formatBytes } from "../ui/format";
import { Icon } from "../ui/Icon";
import { pictureBox } from "./pictureBox";
import { useImage } from "./useImage";
import { c } from "./classes";

/// Whether the element is on screen or close to it. Pictures far up the conversation
/// are not read from the core until someone scrolls near them, and are let go of again.
/// "Close" is measured in the box that scrolls it (marked `data-scroller`): measured
/// against the window, a picture just out of sight in that box would count as far away.
function useNear(ref: React.RefObject<Element | null>) {
  const [near, setNear] = useState(typeof IntersectionObserver === "undefined");
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const watcher = new IntersectionObserver(([entry]) => setNear(entry.isIntersecting), {
      root: el.closest("[data-scroller]"),
      rootMargin: "800px 0px",
    });
    watcher.observe(el);
    return () => watcher.disconnect();
  }, [ref]);
  return near;
}

/// A picture in a message. The space it will take is known before it loads, so the
/// conversation does not jump when it does.
export function Picture({
  room,
  image,
  onOpen,
}: {
  room: string;
  image: ImageRef;
  onOpen: (hash: string) => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const near = useNear(ref);
  const { url, failed, retry } = useImage(room, image.hash, image.available && near);
  const box = pictureBox(image);
  const style = { width: box.width, aspectRatio: `${box.width} / ${box.height}` };
  let inner;
  if (url) {
    inner = (
      <button type="button" className={c("picture")} style={style} onClick={() => onOpen(image.hash)} aria-label="View image">
        <img src={url} alt="" draggable={false} />
      </button>
    );
  } else if (image.available && !failed) {
    // On its way from the core, which takes a moment: its box and nothing else, exactly
    // the size the picture will be, so nothing moves when it is there.
    inner = (
      <div className={c(`picture loading${image.thumb ? " with-thumb" : ""}`)} style={style} aria-busy="true">
        {image.thumb && <img className={c("thumb")} src={image.thumb} alt="" draggable={false} />}
      </div>
    );
  } else {
    const held = image.held && !image.available && !failed;
    inner = (
      <div className={c(`picture waiting${image.thumb ? " with-thumb" : ""}`)} style={style}>
        {image.thumb && <img className={c("thumb")} src={image.thumb} alt="" draggable={false} />}
        {held ? (
          <button type="button" className={c("small load")} onClick={() => fetchImage(room, image.hash)}>
            <Icon name="download" size={15} />
            Load image · {formatBytes(image.size)}
          </button>
        ) : failed ? (
          <>
            <span>This image could not be shown</span>
            <button type="button" className={c("small load")} onClick={retry}>
              Try again
            </button>
          </>
        ) : (
          <>
            <Icon name="image" size={22} />
            <span>Waiting for someone who has this image to be online</span>
          </>
        )}
      </div>
    );
  }
  return (
    <div className={c("picture-slot")} ref={ref}>
      {inner}
    </div>
  );
}
