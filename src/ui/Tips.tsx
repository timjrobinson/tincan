import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { c } from "./classes";

/// Hints for anything with a `data-tip`. Drawn inside the page, never with `title`: the
/// system's own tooltip is a separate little window, and Steam's game mode (gamescope)
/// treats that as the app's new window and rearranges the screen around it.
export function Tips() {
  const [tip, setTip] = useState<{ text: string; rect: DOMRect } | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let over: Element | null = null;
    let timer: number | undefined;
    const hide = () => {
      window.clearTimeout(timer);
      over = null;
      setTip(null);
    };
    const onOver = (e: MouseEvent) => {
      const el = e.target instanceof Element ? e.target.closest("[data-tip]") : null;
      if (el === over) return;
      hide();
      over = el;
      if (!el) return;
      timer = window.setTimeout(() => {
        const text = el.getAttribute("data-tip");
        if (text && el.isConnected) setTip({ text, rect: el.getBoundingClientRect() });
      }, 450);
    };
    document.addEventListener("mouseover", onOver);
    document.addEventListener("mouseleave", hide);
    window.addEventListener("pointerdown", hide, true);
    window.addEventListener("keydown", hide, true);
    window.addEventListener("scroll", hide, true);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("mouseover", onOver);
      document.removeEventListener("mouseleave", hide);
      window.removeEventListener("pointerdown", hide, true);
      window.removeEventListener("keydown", hide, true);
      window.removeEventListener("scroll", hide, true);
    };
  }, []);
  // Below what it describes, or above when there is no room, and never off the edge.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !tip) return;
    const { rect } = tip;
    const [w, h] = [el.offsetWidth, el.offsetHeight];
    const left = rect.left + rect.width / 2 - w / 2;
    const below = rect.bottom + 6 + h <= window.innerHeight - 4;
    el.style.left = `${Math.max(6, Math.min(left, window.innerWidth - w - 6))}px`;
    el.style.top = `${below ? rect.bottom + 6 : Math.max(4, rect.top - h - 6)}px`;
    el.style.visibility = "visible";
  }, [tip]);
  if (!tip) return null;
  return createPortal(
    <div className={c("tip")} ref={ref} role="tooltip">
      {tip.text}
    </div>,
    document.body,
  );
}
