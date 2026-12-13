// Behaviour shared by the pieces in this folder and by forms everywhere: closing on a
// click elsewhere, menus that work from the keyboard, keeping focus inside a dialog, and
// running a command once with its outcome on show.

import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { errorText } from "../api/core";

/// Closes a menu or popover when the person clicks elsewhere or presses Escape. Escape is
/// taken here and goes no further, so it does not also close the dialog underneath.
export function useDismiss(
  open: boolean,
  ref: RefObject<HTMLElement | null>,
  close: (why: "away" | "escape") => void,
) {
  const latest = useRef(close);
  useEffect(() => {
    latest.current = close;
  });
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!ref.current?.contains(e.target as Node)) latest.current("away");
    };
    const key = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      latest.current("escape");
    };
    window.addEventListener("mousedown", away);
    // Capturing, at the window: before anything in the page hears of it.
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("mousedown", away);
      window.removeEventListener("keydown", key, true);
    };
  }, [open, ref]);
}

const ITEMS = '[role="menuitem"]:not(:disabled), [role="option"]:not(:disabled)';

/// Moves between the items of a menu or list with the arrow keys, Home and End.
export function arrowKeys(e: KeyboardEvent<HTMLElement>) {
  const step = { ArrowDown: 1, ArrowUp: -1, Home: 0, End: 0 }[e.key];
  if (step === undefined) return;
  const items = Array.from(e.currentTarget.querySelectorAll<HTMLElement>(ITEMS));
  if (!items.length) return;
  e.preventDefault();
  const at = items.indexOf(document.activeElement as HTMLElement);
  const next =
    e.key === "Home" ? 0 : e.key === "End" ? items.length - 1 : (at + step + items.length) % items.length;
  items[at < 0 && step < 0 ? items.length - 1 : next].focus();
}

/// A button that opens a list of things to do. Spread `trigger` on the button and `list`
/// on what it opens; put `root` on the element that holds both. Opening moves focus to
/// the first item (or the chosen one), the arrow keys move between them, Escape closes
/// and gives focus back to the button.
export function useMenu<T extends HTMLElement = HTMLDivElement>() {
  const [open, setOpen] = useState(false);
  const root = useRef<T>(null);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const close = useCallback(() => setOpen(false), []);
  useDismiss(open, root, (why) => {
    setOpen(false);
    if (why === "escape") button.current?.focus();
  });
  useEffect(() => {
    if (!open) return;
    const items = list.current;
    const first =
      items?.querySelector<HTMLElement>('[role="option"][aria-selected="true"]') ??
      items?.querySelector<HTMLElement>(ITEMS);
    first?.focus();
    items?.scrollIntoView({ block: "nearest" });
  }, [open]);
  return {
    open,
    close,
    root,
    trigger: {
      ref: button,
      "aria-expanded": open,
      onClick: () => setOpen((now) => !now),
    },
    list: { ref: list, onKeyDown: arrowKeys },
    /// For an item: closes the menu, then does the thing.
    pick: (fn: () => void) => () => {
      setOpen(false);
      // The item is about to go; without this, focus would fall back to the page.
      button.current?.focus();
      fn();
    },
  };
}

const FOCUSABLE =
  'a[href], button:not(:disabled), input:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

/// What a dialog owes the keyboard. Focus goes into it once, when it opens (never again:
/// re-rendering because something happened in a chatroom must not move it). Tab stays
/// inside. Escape closes, unless something inside took it first. Focus goes back to
/// where it was when the dialog goes away.
export function useModalFocus(ref: RefObject<HTMLElement | null>, onClose?: () => void) {
  const close = useRef(onClose);
  useEffect(() => {
    close.current = onClose;
  });
  useEffect(() => {
    const el = ref.current;
    const before = document.activeElement as HTMLElement | null;
    if (el && !el.contains(document.activeElement)) {
      (el.querySelector<HTMLElement>("input, textarea, button.primary") ?? el).focus();
    }
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented) {
        close.current?.();
      } else if (e.key === "Tab" && el) {
        const all = Array.from(el.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
          (x) => x.getClientRects().length > 0 || x === document.activeElement,
        );
        const [first, last] = [all[0], all.at(-1)];
        const at = document.activeElement;
        if (!first || !last) {
          e.preventDefault();
          el.focus();
        } else if (!el.contains(at)) {
          e.preventDefault();
          first.focus();
        } else if (e.shiftKey && (at === first || at === el)) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && at === last) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      if (before?.isConnected) before.focus();
    };
  }, [ref]);
}

/// Runs something the person asked for, once at a time: a second press while the first
/// is still going does nothing. `error` is why the last one failed, for showing beside
/// the button; whatever asked stays open so they can try again.
export function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const running = useRef(false);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const go = useCallback(async (fn: () => Promise<unknown>): Promise<boolean> => {
    if (running.current) return false;
    running.current = true;
    setBusy(true);
    setError(null);
    let ok = true;
    try {
      await fn();
    } catch (err) {
      ok = false;
      if (alive.current) setError(errorText(err));
    }
    running.current = false;
    if (alive.current) setBusy(false);
    return ok;
  }, []);
  return { busy, error, go };
}

/// Whether a media query holds, kept up to date.
export function useMedia(query: string) {
  const [matches, setMatches] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const media = window.matchMedia(query);
    const update = () => setMatches(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [query]);
  return matches;
}
