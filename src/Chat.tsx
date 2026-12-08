import { Fragment, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { openExternal, type Message, type Room } from "./api";
import { currentChannel, loadOlder, run, threadKey, useStore } from "./store";
import { Avatar, Icon, shortId } from "./ui";

const GROUP_GAP = 5 * 60 * 1000;
const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const dayFmt = new Intl.DateTimeFormat(undefined, {
  weekday: "long",
  month: "long",
  day: "numeric",
  year: "numeric",
});

function dayLabel(ts: number) {
  const day = new Date(ts).toDateString();
  const now = new Date();
  if (day === now.toDateString()) return "Today";
  now.setDate(now.getDate() - 1);
  if (day === now.toDateString()) return "Yesterday";
  return dayFmt.format(ts);
}

function linkify(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  const re = /https?:\/\/[^\s<>"']+/gi;
  let last = 0;
  for (const match of text.matchAll(re)) {
    // Punctuation right after a link is almost always the sentence's, not the link's.
    const url = match[0].replace(/[.,;:!?)\]}]+$/, "");
    const start = match.index;
    if (start > last) out.push(text.slice(last, start));
    out.push(
      <a
        key={start}
        href={url}
        onClick={(e) => {
          e.preventDefault();
          void openExternal(url);
        }}
      >
        {url}
      </a>,
    );
    last = start + url.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

export function Chat({ room }: { room: Room }) {
  const channelId = useStore(currentChannel);
  const channel = room.channels.find((c) => c.id === channelId);
  const key = channelId === undefined ? "" : threadKey(room.id, channelId);
  const thread = useStore((s) => s.threads[key]);
  const items = thread?.items ?? [];
  const names = new Map(room.members.map((m) => [m.id, m.name]));
  const nameOf = (id: string) => names.get(id) ?? shortId(id);

  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const anchor = useRef<{ first: string | undefined; height: number }>({ first: undefined, height: 0 });

  // Jump to the newest message when switching channel.
  useLayoutEffect(() => {
    stick.current = true;
    anchor.current = { first: undefined, height: 0 };
  }, [key]);

  // Follow new messages if already at the bottom; hold position when older ones are added
  // above.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const first = items[0]?.id;
    if (stick.current) {
      el.scrollTop = el.scrollHeight;
    } else if (anchor.current.first !== undefined && first !== anchor.current.first) {
      el.scrollTop += el.scrollHeight - anchor.current.height;
    }
    anchor.current = { first, height: el.scrollHeight };
  }, [items, key]);

  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    if (el.scrollTop < 120 && thread?.more && !thread.loading) void loadOlder();
  };

  if (!channel) {
    return (
      <main className="center">
        <div className="pulse" />
        <p>Syncing with the chatroom…</p>
      </main>
    );
  }

  const rows: ReactNode[] = [];
  let prev: Message | undefined;
  for (const m of items) {
    const newDay = !prev || new Date(prev.ts).toDateString() !== new Date(m.ts).toDateString();
    if (newDay) {
      rows.push(
        <div className="day" key={`day-${m.id}`}>
          <span>{dayLabel(m.ts)}</span>
        </div>,
      );
    }
    if (m.kind === "system") {
      rows.push(
        <div className="system" key={m.id}>
          <strong>{nameOf(m.author)}</strong>{" "}
          {m.text === "joined" ? "joined the chatroom" : "was removed from the chatroom"}
          <time>{timeFmt.format(m.ts)}</time>
        </div>,
      );
    } else {
      const head =
        newDay || !prev || prev.kind !== "text" || prev.author !== m.author || m.ts - prev.ts > GROUP_GAP;
      rows.push(
        <div className={`msg${head ? " head" : ""}`} key={m.id}>
          {head ? (
            <Avatar id={m.author} name={nameOf(m.author)} size={38} />
          ) : (
            <time className="gutter">{timeFmt.format(m.ts)}</time>
          )}
          <div className="body">
            {head && (
              <div className="meta">
                <strong>{nameOf(m.author)}</strong>
                <time>{timeFmt.format(m.ts)}</time>
              </div>
            )}
            <div className="text">{linkify(m.text)}</div>
          </div>
        </div>,
      );
    }
    prev = m;
  }

  return (
    <main className="chat">
      <header className="chat-header">
        <Icon name="hash" size={20} />
        <h1>{channel.name}</h1>
      </header>
      <div className="messages" ref={scroller} onScroll={onScroll}>
        <div className="messages-inner">
          {thread?.loaded && !thread.more && (
            <div className="beginning">
              <div className="mark">
                <Icon name="hash" size={26} />
              </div>
              <h2>Welcome to #{channel.name}</h2>
              <p>This is the start of the channel. Only members of {room.name} can read it.</p>
            </div>
          )}
          {thread?.loading && <div className="loading">Loading…</div>}
          <Fragment>{rows}</Fragment>
        </div>
      </div>
      <Composer key={key} room={room.id} channel={channel.id} name={channel.name} />
    </main>
  );
}

function Composer({ room, channel, name }: { room: string; channel: number; name: string }) {
  const [text, setText] = useState("");
  const ref = useRef<HTMLTextAreaElement>(null);
  useEffect(() => ref.current?.focus(), []);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [text]);

  const send = async () => {
    const body = text.trim();
    if (!body) return;
    setText("");
    const ok = await run("send_message", { room, channel, text: body });
    // Give the words back if they did not go out.
    if (ok === undefined) setText((now) => now || body);
  };

  return (
    <form
      className="composer"
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      <textarea
        ref={ref}
        rows={1}
        value={text}
        maxLength={8000}
        placeholder={`Message #${name}`}
        aria-label={`Message #${name}`}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            void send();
          }
        }}
      />
      <button className="ghost icon-btn" disabled={!text.trim()} aria-label="Send" title="Send">
        <Icon name="send" />
      </button>
    </form>
  );
}
