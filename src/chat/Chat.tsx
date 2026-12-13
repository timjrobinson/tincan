import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { Channel, Room } from "../api/types";
import { currentChannel, loadOlder, setAtBottom, setPane, threadKey, useStore } from "../state";
import { StreamStage } from "../stream/Stage";
import { Icon } from "../ui/Icon";
import { Composer, type ComposerHandle } from "./Composer";
import { Lightbox } from "./Lightbox";
import { MessageList } from "./MessageList";

export function Chat({ room }: { room: Room }) {
  const channelId = useStore(currentChannel);
  const channel = room.channels.find((c) => c.id === channelId);
  if (!channel) {
    return (
      <main className="center">
        <div className="pulse" />
        <p>Syncing with the chatroom…</p>
      </main>
    );
  }
  // Keyed by the channel: scroll position, the picture being viewed and the draft all
  // belong to one conversation and start afresh in the next.
  return <Conversation key={threadKey(room.id, channel.id)} room={room} channel={channel} />;
}

function Conversation({ room, channel }: { room: Room; channel: Channel }) {
  const key = threadKey(room.id, channel.id);
  const thread = useStore((s) => s.threads[key]);
  const ignored = useStore((s) => s.settings.ignored);
  const all = thread?.items;
  // What an ignored person wrote before they were ignored stays out of sight too.
  const items = useMemo(
    () => (all ?? []).filter((m) => m.kind !== "text" || !ignored.includes(m.author)),
    [all, ignored],
  );
  const [viewing, setViewing] = useState<string | null>(null);
  const [dropping, setDropping] = useState(false);
  const composer = useRef<ComposerHandle>(null);

  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const anchor = useRef<{ first: string | undefined; height: number }>({ first: undefined, height: 0 });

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
  }, [items]);

  // The room for messages changes when a stream opens above or the draft grows below.
  // Someone reading the newest message should still be reading it afterwards.
  useEffect(() => {
    const el = scroller.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => {
      if (stick.current) el.scrollTop = el.scrollHeight;
    });
    watcher.observe(el);
    return () => watcher.disconnect();
  }, []);

  // A new conversation starts at its end, and what arrives there is in view.
  useEffect(() => {
    setAtBottom(true);
    return () => setAtBottom(true);
  }, []);

  const more = !!thread?.more && !!thread.loaded;
  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    setAtBottom(stick.current);
    if (el.scrollTop < 120 && more && !thread?.loading && !thread?.error) void loadOlder();
  };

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
        // Handed over once, to the draft of the conversation it was dropped on.
        composer.current?.attach(Array.from(e.dataTransfer.files));
      }}
    >
      <header className="chat-header">
        <button
          type="button"
          className="ghost icon-btn only-narrow"
          onClick={() => setPane("nav")}
          aria-label="Chatrooms and channels"
        >
          <Icon name="menu" size={20} />
        </button>
        <Icon name="hash" size={20} />
        <h1>{channel.name}</h1>
        <button
          type="button"
          className="ghost icon-btn only-mid"
          onClick={() => setPane("members")}
          aria-label="Members"
        >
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
          {thread?.error && !thread.loading && (
            <div className="loading" role="alert">
              Messages could not be loaded: {thread.error}{" "}
              <button type="button" className="small" onClick={() => void loadOlder()}>
                Try again
              </button>
            </div>
          )}
          {/* Also the way on when what is loaded does not fill the window, so there is
              nothing to scroll: every message so far was from someone ignored, say. */}
          {more && !thread?.loading && !thread?.error && (
            <div className="loading">
              <button type="button" className="ghost small" onClick={() => void loadOlder()}>
                Load older messages
              </button>
            </div>
          )}
          <MessageList room={room} items={items} onOpen={setViewing} />
        </div>
      </div>
      <Composer ref={composer} room={room.id} channel={channel.id} name={channel.name} />
      {viewing && <Lightbox room={room.id} hash={viewing} onClose={() => setViewing(null)} />}
    </main>
  );
}
