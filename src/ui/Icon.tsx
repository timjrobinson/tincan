import type { ReactNode } from "react";
import { c } from "./classes";

const paths = {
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
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof paths;

export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg
      className={c("icon")}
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
