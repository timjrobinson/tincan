import { useRef } from "react";
import { useModalFocus } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { useImage } from "./useImage";
import { c } from "./classes";

/// One picture, as large as the window allows. It holds the picture for itself, so it
/// stays shown whatever the conversation behind it lets go of.
export function Lightbox({ room, hash, onClose }: { room: string; hash: string; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref, onClose);
  const { url, failed } = useImage(room, hash, true);
  return (
    <div
      className={c("lightbox")}
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label="Image"
      ref={ref}
      tabIndex={-1}
    >
      {url ? (
        <img src={url} alt="" />
      ) : (
        <p className={c("lightbox-note")}>{failed ? "This image could not be shown" : "Loading…"}</p>
      )}
      <button type="button" className={c("ghost icon-btn lightbox-close")} onClick={onClose} aria-label="Close">
        <Icon name="x" size={22} />
      </button>
    </div>
  );
}
