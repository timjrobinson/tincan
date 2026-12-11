import { StreamStage } from "./Stream";
import { Fragment, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { openExternal, type ImageRef, type Message, type Room } from "./api";
import { prepareImage, useImage, type Outgoing } from "./images";
import { currentChannel, fetchImage, loadOlder, run, setPane, threadKey, toast, useStore } from "./store";
import { Avatar, formatBytes, Icon, shortId, Who } from "./ui";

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

/// A message long enough to push everything else off the screen is shown cut short.
const LONG_CHARS = 1500;
const LONG_LINES = 24;

function Text({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  // Marks piled on one letter, the way text is made to spill over the lines around it.
  const clean = text.replace(/(\p{M}{3})\p{M}+/gu, "$1");
  const lines = clean.split("\n");
  const long = clean.length > LONG_CHARS || lines.length > LONG_LINES;
  const shown =
    long && !open ? lines.slice(0, LONG_LINES).join("\n").slice(0, LONG_CHARS).trimEnd() + "…" : clean;
  return (
    <div className="text">
      {linkify(shown)}
      {long && (
        <button className="ghost small show-more" onClick={() => setOpen(!open)}>
          {open ? "Show less" : "Show more"}
        </button>
      )}
    </div>
  );
}

export function Chat({ room }: { room: Room }) {
  const channelId = useStore(currentChannel);
  const channel = room.channels.find((c) => c.id === channelId);
  const key = channelId === undefined ? "" : threadKey(room.id, channelId);
  const thread = useStore((s) => s.threads[key]);
  const ignored = useStore((s) => s.settings.ignored);
  // What an ignored person wrote before they were ignored stays out of sight too.
  const all = thread?.items ?? [];
  const items = ignored.length ? all.filter((m) => m.kind !== "text" || !ignored.includes(m.author)) : all;
  const names = new Map(room.members.map((m) => [m.id, m.name]));
  const nameOf = (id: string) => names.get(id) ?? shortId(id);
  const [viewing, setViewing] = useState<string | null>(null);
  const [dropping, setDropping] = useState(false);
  const [dropped, setDropped] = useState<File[]>([]);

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
          <Who id={m.author} name={nameOf(m.author)}>
            <strong>{nameOf(m.author)}</strong>
          </Who>{" "}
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
            <Who id={m.author} name={nameOf(m.author)}>
              <Avatar id={m.author} name={nameOf(m.author)} size={38} />
            </Who>
          ) : (
            <time className="gutter">{timeFmt.format(m.ts)}</time>
          )}
          <div className="body">
            {head && (
              <div className="meta">
                <Who id={m.author} name={nameOf(m.author)}>
                  <strong>{nameOf(m.author)}</strong>
                </Who>
                <time>{timeFmt.format(m.ts)}</time>
              </div>
            )}
            {m.image && <Picture room={room.id} image={m.image} onOpen={setViewing} />}
            {m.text && <Text text={m.text} />}
          </div>
        </div>,
      );
    }
    prev = m;
  }

  return (
    <main
      className={`chat${dropping ? " dropping" : ""}`}
      onDragOver={(e) => {
        if (!e.dataTransfer.types.includes("Files")) return;
        e.preventDefault();
        setDropping(true);
      }}
      onDragLeave={(e) => e.currentTarget === e.target && setDropping(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDropping(false);
        setDropped(Array.from(e.dataTransfer.files));
      }}
    >
      <header className="chat-header">
        <button className="ghost icon-btn only-narrow" onClick={() => setPane("nav")} aria-label="Chatrooms and channels">
          <Icon name="menu" size={20} />
        </button>
        <Icon name="hash" size={20} />
        <h1>{channel.name}</h1>
        <button className="ghost icon-btn only-mid" onClick={() => setPane("members")} aria-label="Members">
          <Icon name="people" size={20} />
        </button>
      </header>
      <StreamStage />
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
      <Composer key={key} room={room.id} channel={channel.id} name={channel.name} dropped={dropped} />
      {viewing && <Lightbox url={viewing} onClose={() => setViewing(null)} />}
    </main>
  );
}

/// A picture in a message. The space it will take is known before it loads, so the
/// conversation does not jump when it does.
function Picture({ room, image, onOpen }: { room: string; image: ImageRef; onOpen: (url: string) => void }) {
  const { url, failed } = useImage(room, image.hash, image.available);
  const scale = Math.min(1, 420 / image.width, 320 / image.height);
  const style = {
    width: Math.max(40, Math.round(image.width * scale)),
    aspectRatio: `${image.width} / ${image.height}`,
  };
  if (!url) {
    const held = image.held && !image.available && !failed;
    return (
      <div className={`picture waiting${image.thumb ? " with-thumb" : ""}`} style={style}>
        {image.thumb && <img className="thumb" src={image.thumb} alt="" draggable={false} />}
        {held ? (
          <button className="small load" onClick={() => fetchImage(room, image.hash)}>
            <Icon name="download" size={15} />
            Load image · {formatBytes(image.size)}
          </button>
        ) : (
          <>
            <Icon name="image" size={22} />
            <span>
              {failed
                ? "This image could not be shown"
                : image.available
                  ? "Loading…"
                  : "Waiting for someone who has this image to be online"}
            </span>
          </>
        )}
      </div>
    );
  }
  return (
    <button className="picture" style={style} onClick={() => onOpen(url)} aria-label="View image">
      <img src={url} alt="" draggable={false} />
    </button>
  );
}

function Lightbox({ url, onClose }: { url: string; onClose: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="lightbox" onClick={onClose} role="dialog" aria-modal="true" aria-label="Image">
      <img src={url} alt="" />
    </div>
  );
}

function Composer({
  room,
  channel,
  name,
  dropped,
}: {
  room: string;
  channel: number;
  name: string;
  dropped: File[];
}) {
  const [text, setText] = useState("");
  const [images, setImages] = useState<Outgoing[]>([]);
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLTextAreaElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  useEffect(() => {
    // Not on a phone: it would open the keyboard over the conversation.
    if (window.matchMedia("(pointer: fine)").matches) ref.current?.focus();
  }, []);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [text]);

  const attach = async (files: Iterable<Blob>) => {
    for (const file of files) {
      if (!file.type.startsWith("image/")) {
        toast("Only images can be sent for now");
        continue;
      }
      try {
        const image = await prepareImage(file);
        setImages((now) => (now.length < 10 ? [...now, image] : now));
      } catch (err) {
        toast(err instanceof Error ? err.message : String(err));
      }
    }
    ref.current?.focus();
  };
  useEffect(() => {
    if (dropped.length) void attach(dropped);
  }, [dropped]);
  const discard = (image: Outgoing) => {
    URL.revokeObjectURL(image.preview);
    setImages((now) => now.filter((i) => i !== image));
  };

  const send = async () => {
    const body = text.trim();
    if (busy || (!body && !images.length)) return;
    setText("");
    if (!images.length) {
      const ok = await run("send_message", { room, channel, text: body });
      // Give the words back if they did not go out.
      if (ok === undefined) setText((now) => now || body);
      return;
    }
    // The words go with the first picture.
    setBusy(true);
    let caption = body;
    for (const image of images) {
      const { data, width, height, thumb } = image;
      const ok = await run("send_image", { room, channel, data, width, height, thumb, text: caption });
      if (ok === undefined) {
        setText((now) => now || caption);
        break;
      }
      caption = "";
      discard(image);
    }
    setBusy(false);
  };

  return (
    <form
      className="composer"
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      {images.length > 0 && (
        <div className="attachments">
          {images.map((image) => (
            <div key={image.preview} className="attachment">
              <img src={image.preview} alt="" />
              <button
                type="button"
                className="icon-btn small"
                onClick={() => discard(image)}
                aria-label="Remove image"
                data-tip="Remove image"
                disabled={busy}
              >
                <Icon name="x" size={13} />
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="composer-row">
        <input
          ref={picker}
          type="file"
          accept="image/*"
          multiple
          hidden
          onChange={(e) => {
            void attach(Array.from(e.target.files ?? []));
            e.target.value = "";
          }}
        />
        <button
          type="button"
          className="ghost icon-btn attach"
          onClick={() => picker.current?.click()}
          aria-label="Add an image"
          data-tip="Add an image"
        >
          <Icon name="image" />
        </button>
        <textarea
          ref={ref}
          rows={1}
          value={text}
          maxLength={8000}
          placeholder={images.length ? "Add a caption" : `Message #${name}`}
          aria-label={`Message #${name}`}
          onChange={(e) => setText(e.target.value)}
          onPaste={(e) => {
            const files = Array.from(e.clipboardData.files).filter((f) => f.type.startsWith("image/"));
            if (!files.length) return;
            e.preventDefault();
            void attach(files);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void send();
            }
          }}
        />
        <button
          className="ghost icon-btn"
          disabled={busy || (!text.trim() && !images.length)}
          aria-label="Send"
          data-tip="Send"
        >
          <Icon name="send" />
        </button>
      </div>
    </form>
  );
}
