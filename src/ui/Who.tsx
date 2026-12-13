import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { fingerprint, KeyArt } from "./KeyArt";
import { c } from "./classes";

/// Wraps a name or avatar. Resting the pointer on it, tapping it, or pressing Enter on
/// it shows who that really is: the picture and fingerprint of their profile key. A
/// device speaks for a person only once it has proven the key is theirs; each message is
/// signed by the device that wrote it.
export function Who({
  id,
  name,
  note,
  className,
  children,
}: {
  id: string;
  name: string;
  note?: string;
  className?: string;
  children: ReactNode;
}) {
  const [at, setAt] = useState<{ left: number; top: number } | null>(null);
  const ref = useRef<HTMLSpanElement>(null);
  const timer = useRef<number>(undefined);
  /// The press that is about to become a click began while the card was showing, and
  /// has already closed it: the click must not open it again.
  const closedByPress = useRef(false);
  const card = useId();
  const show = () => {
    const el = ref.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const [w, h] = [264, 132];
    const below = r.bottom + 8 + h <= window.innerHeight;
    setAt({
      left: Math.max(8, Math.min(r.left, window.innerWidth - w - 8)),
      top: below ? r.bottom + 8 : Math.max(8, r.top - h - 8),
    });
  };
  const hide = () => {
    window.clearTimeout(timer.current);
    setAt(null);
  };
  useEffect(() => {
    if (!at) return;
    // It is pinned to where the name was: once that moves, it is in the wrong place.
    const gone = () => {
      window.clearTimeout(timer.current);
      setAt(null);
    };
    const press = (e: PointerEvent) => {
      closedByPress.current = !!ref.current?.contains(e.target as Node);
      gone();
    };
    window.addEventListener("scroll", gone, true);
    window.addEventListener("pointerdown", press, true);
    return () => {
      window.removeEventListener("scroll", gone, true);
      window.removeEventListener("pointerdown", press, true);
    };
  }, [at]);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  return (
    <span
      ref={ref}
      className={c(`who-target${className ? ` ${className}` : ""}`)}
      role="button"
      tabIndex={0}
      aria-label={`${name}: show their key picture`}
      aria-expanded={!!at}
      aria-describedby={at ? card : undefined}
      onMouseEnter={() => {
        window.clearTimeout(timer.current);
        timer.current = window.setTimeout(show, 350);
      }}
      onMouseLeave={hide}
      onBlur={hide}
      onClick={() => {
        if (closedByPress.current) closedByPress.current = false;
        else if (at) hide();
        else show();
      }}
      onKeyDown={(e) => {
        if (e.target !== e.currentTarget) return;
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          if (at) hide();
          else show();
        } else if (e.key === "Escape" && at) {
          e.preventDefault();
          e.stopPropagation();
          hide();
        }
      }}
    >
      {children}
      {at &&
        createPortal(
          <div className={c("who-card")} style={at} role="tooltip" id={card}>
            <KeyArt id={id} size={96} />
            <div>
              <strong>{name}</strong>
              <code>{fingerprint(id)}</code>
              <span>
                {note ? `${note} · ` : ""}This picture is drawn from their profile key. Someone else
                using the same name gets a different one.
              </span>
            </div>
          </div>,
          document.body,
        )}
    </span>
  );
}
