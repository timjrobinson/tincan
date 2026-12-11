import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";

const paths: Record<string, ReactNode> = {
  hash: <path d="M9 4 7 20M17 4l-2 16M4 9h17M3 15h17" />,
  speaker: (
    <>
      <path d="M4 9.5v5h3.5L12 18V6L7.5 9.5H4Z" />
      <path d="M15.5 9a4.2 4.2 0 0 1 0 6M18 6.5a8 8 0 0 1 0 11" />
    </>
  ),
  mic: (
    <>
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3" />
    </>
  ),
  "mic-off": (
    <>
      <path d="M15 10.5V6a3 3 0 0 0-5.7-1.3M9 9v2a3 3 0 0 0 4.6 2.5" />
      <path d="M5.5 11.5a6.5 6.5 0 0 0 10.4 5.2M18.5 11.5a6.4 6.4 0 0 1-.6 2.7M12 18v3M4 4l16 16" />
    </>
  ),
  hangup: (
    <path d="M3.5 14.5c0-1 .3-2 1-2.6C6.3 10.3 9 9.5 12 9.5s5.7.8 7.5 2.4c.7.6 1 1.6 1 2.6v.7c0 .6-.5 1-1.1.9l-2.9-.5a1 1 0 0 1-.8-1v-1.7a11 11 0 0 0-7.4 0v1.7a1 1 0 0 1-.8 1l-2.9.5c-.6.1-1.1-.3-1.1-.9v-.7Z" />
  ),
  plus: <path d="M12 5v14M5 12h14" />,
  screen: (
    <>
      <rect x="3" y="4.5" width="18" height="12" rx="2" />
      <path d="M8.5 20h7M12 16.5V20" />
    </>
  ),
  expand: <path d="M9 4H4v5M15 4h5v5M9 20H4v-5M15 20h5v-5" />,
  shrink: <path d="M4 9h5V4M20 9h-5V4M4 15h5v5M20 15h-5v5" />,
  sliders: <path d="M4 8h9M17 8h3M4 16h3M11 16h9M15 5.5v5M9 13.5v5" />,
  copy: (
    <>
      <rect x="9" y="9" width="11" height="11" rx="2" />
      <path d="M5 15V6a2 2 0 0 1 2-2h8" />
    </>
  ),
  check: <path d="m5 12.5 4.5 4.5L19 7.5" />,
  x: <path d="M6 6l12 12M18 6 6 18" />,
  crown: <path d="M4 18h16M4.5 15 3 7l5 3.5L12 5l4 5.5L21 7l-1.5 8h-15Z" />,
  pencil: <path d="M4 20h4L19.5 8.5a2.1 2.1 0 0 0-3-3L5 17v3ZM14.5 7.5l3 3" />,
  gear: (
    <>
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 13.5a7.6 7.6 0 0 0 0-3l1.9-1.4-2-3.4-2.2.9a7.6 7.6 0 0 0-2.6-1.5L14 2.8h-4l-.5 2.3a7.6 7.6 0 0 0-2.6 1.5l-2.2-.9-2 3.4 1.9 1.4a7.6 7.6 0 0 0 0 3l-1.9 1.4 2 3.4 2.2-.9a7.6 7.6 0 0 0 2.6 1.5l.5 2.3h4l.5-2.3a7.6 7.6 0 0 0 2.6-1.5l2.2.9 2-3.4-1.9-1.4Z" />
    </>
  ),
  chevron: <path d="m6 9 6 6 6-6" />,
  send: <path d="M4 12 20 4l-5 16-3.5-6.5L4 12Zm7.5 1.5L20 4" />,
  clock: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 7.5V12l3 2" />
    </>
  ),
  image: (
    <>
      <rect x="3.5" y="4.5" width="17" height="15" rx="2.5" />
      <circle cx="9" cy="10" r="1.6" />
      <path d="m4.5 17.5 5-4.5 3.5 3 2.5-2 4 3.5" />
    </>
  ),
  menu: <path d="M4 7h16M4 12h16M4 17h16" />,
  people: (
    <>
      <circle cx="9" cy="8.5" r="3.2" />
      <path d="M3 19.5c.4-3.2 2.8-5 6-5s5.6 1.8 6 5M15.5 5.6a3.2 3.2 0 0 1 0 5.8M17.5 14.8c2 .6 3.2 2.2 3.5 4.7" />
    </>
  ),
  devices: (
    <>
      <rect x="2.5" y="5" width="12.5" height="9.5" rx="1.5" />
      <path d="M6 18.5h5M8.5 14.5v4" />
      <rect x="16" y="9" width="5.5" height="10.5" rx="1.3" />
    </>
  ),
  more: (
    <>
      <circle cx="5.5" cy="12" r="1.1" />
      <circle cx="12" cy="12" r="1.1" />
      <circle cx="18.5" cy="12" r="1.1" />
    </>
  ),
  download: <path d="M12 4v11M7.5 11 12 15.5 16.5 11M5 19.5h14" />,
  alert: <path d="M12 4.5 21 19.5H3L12 4.5ZM12 10.5v4M12 17v.5" />,
  "bell-off": (
    <path d="M9.5 19.5a2.6 2.6 0 0 0 5 0M6.5 9.5V11c0 2-.8 3.7-2 5h11M17.5 13.5V10a5.5 5.5 0 0 0-8.3-4.7M4 4l16 16" />
  ),
  lock: (
    <>
      <rect x="5" y="11" width="14" height="9" rx="2" />
      <path d="M8 11V8a4 4 0 0 1 8 0v3" />
    </>
  ),
};

export function Icon({ name, size = 18 }: { name: keyof typeof paths | string; size?: number }) {
  return (
    <svg
      className="icon"
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {paths[name]}
    </svg>
  );
}

export function hueOf(id: string) {
  return parseInt(id.slice(0, 6) || "0", 16) % 360;
}

export function initials(name: string) {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters = words.length > 1 ? [words[0], words[1]] : [words[0] ?? "?"];
  return letters
    .map((w) => Array.from(w)[0] ?? "")
    .join("")
    .toUpperCase();
}

export function Avatar({
  id,
  name,
  size = 36,
  speaking,
}: {
  id: string;
  name: string;
  size?: number;
  speaking?: boolean;
}) {
  return (
    <span
      className={`avatar${speaking ? " speaking" : ""}`}
      style={{
        width: size,
        height: size,
        fontSize: Math.round(size * 0.4),
        background: `hsl(${hueOf(id)} 42% 42%)`,
      }}
      aria-hidden="true"
    >
      {initials(name)}
    </span>
  );
}

function keyBytes(id: string) {
  const bytes: number[] = [];
  for (let i = 0; i + 1 < id.length; i += 2) bytes.push(parseInt(id.slice(i, i + 2), 16) || 0);
  while (bytes.length < 32) bytes.push(0);
  return bytes;
}

/// A picture drawn from a public key: 64 bits of it decide the pattern, more decide the
/// colours. Two different keys give visibly different pictures, so a second person using
/// someone's name cannot also have their picture.
export function KeyArt({ id, size = 96 }: { id: string; size?: number }) {
  const b = keyBytes(id);
  const hue = ((b[8] << 8) | b[9]) % 360;
  const inks = [
    `hsl(${hue} 72% 60%)`,
    `hsl(${(hue + 80 + (b[10] % 80)) % 360} 62% 50%)`,
    `hsl(${(hue + 190 + (b[11] % 90)) % 360} 78% 72%)`,
  ];
  const cells: ReactNode[] = [];
  for (let row = 0; row < 8; row++) {
    for (let col = 0; col < 4; col++) {
      const v = (b[row] >> (col * 2)) & 3;
      if (!v) continue;
      // Mirrored left to right, which is what makes it read as a figure.
      for (const x of [col, 7 - col]) {
        cells.push(<rect key={`${row}-${x}`} x={x + 1} y={row + 1} width="1.03" height="1.03" fill={inks[v - 1]} />);
      }
    }
  }
  return (
    <svg className="key-art" width={size} height={size} viewBox="0 0 10 10" role="img" aria-label="Key picture">
      <rect width="10" height="10" rx="1.6" fill={`hsl(${hue} 28% 13%)`} />
      {cells}
    </svg>
  );
}

export const fingerprint = (id: string) =>
  `${id.slice(0, 4)} ${id.slice(4, 8)} ${id.slice(8, 12)} … ${id.slice(-8, -4)} ${id.slice(-4)}`;

/// Wraps a name or avatar. Resting the pointer on it (or tapping it) shows who that really
/// is: the picture and fingerprint of the key their messages are signed with.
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
    window.addEventListener("scroll", hide, true);
    window.addEventListener("pointerdown", hide, true);
    return () => {
      window.removeEventListener("scroll", hide, true);
      window.removeEventListener("pointerdown", hide, true);
    };
  }, [at]);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  return (
    <span
      ref={ref}
      className={`who-target${className ? ` ${className}` : ""}`}
      onMouseEnter={() => {
        window.clearTimeout(timer.current);
        timer.current = window.setTimeout(show, 350);
      }}
      onMouseLeave={hide}
      onClick={() => (at ? hide() : show())}
    >
      {children}
      {at &&
        createPortal(
          <div className="who-card" style={at} role="tooltip">
            <KeyArt id={id} size={96} />
            <div>
              <strong>{name}</strong>
              <code>{fingerprint(id)}</code>
              <span>
                {note ? `${note} · ` : ""}This picture is drawn from the key that signs their messages.
                Someone else using the same name gets a different one.
              </span>
            </div>
          </div>,
          document.body,
        )}
    </span>
  );
}

export function Modal({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose?: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose?.();
    window.addEventListener("keydown", onKey);
    const first = ref.current?.querySelector<HTMLElement>("input, textarea, button.primary");
    first?.focus();
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose?.()}>
      <div className="modal" role="dialog" aria-modal="true" aria-label={title} ref={ref}>
        <header>
          <h2>{title}</h2>
          {onClose && (
            <button className="ghost icon-btn" onClick={onClose} aria-label="Close">
              <Icon name="x" />
            </button>
          )}
        </header>
        {children}
      </div>
    </div>
  );
}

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
    <div className="tip" ref={ref} role="tooltip">
      {tip.text}
    </div>,
    document.body,
  );
}

/// A drop-down list drawn inside the page. (A `<select>` opens a window of the system's
/// own, with the same trouble as its tooltips.)
export function Picker<T extends string | number>({
  label,
  value,
  options,
  onChange,
  disabled,
}: {
  label: string;
  value: T;
  options: [T, string][];
  onChange: (value: T) => void;
  disabled?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  useDismiss(open, ref, () => setOpen(false));
  useEffect(() => {
    if (open) list.current?.scrollIntoView({ block: "nearest" });
  }, [open]);
  const current = options.find(([v]) => v === value)?.[1] ?? "Custom";
  return (
    <div className="picker" ref={ref}>
      <button
        type="button"
        className="picker-button"
        aria-label={`${label}: ${current}`}
        aria-haspopup="listbox"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen(!open)}
      >
        <span>{current}</span>
        <Icon name="chevron" size={15} />
      </button>
      {open && (
        <div className="picker-list" role="listbox" aria-label={label} ref={list}>
          {options.map(([v, text]) => (
            <button
              type="button"
              key={v}
              role="option"
              aria-selected={v === value}
              onClick={() => {
                setOpen(false);
                if (v !== value) onChange(v);
              }}
            >
              {text}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

export const shortId = (id: string) => `${id.slice(0, 6)}…${id.slice(-4)}`;

export function formatBytes(n: number) {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(n >= 10 * 1024 * 1024 ? 0 : 1)} MB`;
  return `${Math.max(1, Math.round(n / 1024))} KB`;
}

/// Closes a menu or popover when the person clicks elsewhere or presses Escape.
export function useDismiss(open: boolean, ref: React.RefObject<HTMLElement | null>, close: () => void) {
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => !ref.current?.contains(e.target as Node) && close();
    const key = (e: KeyboardEvent) => e.key === "Escape" && close();
    window.addEventListener("mousedown", away);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("mousedown", away);
      window.removeEventListener("keydown", key);
    };
  }, [open]);
}
