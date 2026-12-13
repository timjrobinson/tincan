import { useEffect, useMemo, useRef, useState } from "react";
import type { Channel, Room } from "../api/types";
import { currentChannel, loadOlder, setAtBottom, setPane, threadKey, useStore } from "../state";
import { StreamStage } from "../stream/Stage";
import { Icon } from "../ui/Icon";
import { Composer, type ComposerHandle } from "./Composer";
import { Lightbox } from "./Lightbox";
import { MessageList } from "./MessageList";
import { c } from "./classes";

export function Chat({ room }: { room: Room }) {
  const channelId = useStore(currentChannel);
  const channel = room.channels.find((c) => c.id === channelId);
  if (!channel) {
    return (
      <main className={c("center")}>
        <div className={c("pulse")} />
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

  // A new conversation starts at its end, and what arrives there is in view.
  useEffect(() => {
    setAtBottom(true);
    return () => setAtBottom(true);
  }, []);

  const more = !!thread?.more && !!thread.loaded;
  const wantOlder = more && !thread?.loading && !thread?.error;

  return (
    <main
      className={c(`chat${dropping ? " dropping" : ""}`)}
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
      <header className={c("chat-header")}>
        <button
          type="button"
          className={c("ghost icon-btn only-narrow")}
          onClick={() => setPane("nav")}
          aria-label="Chatrooms and channels"
        >
          <Icon name="menu" size={20} />
        </button>
        <Icon name="hash" size={20} />
        <h1>{channel.name}</h1>
        <button
          type="button"
          className={c("ghost icon-btn only-mid")}
          onClick={() => setPane("members")}
          aria-label="Members"
        >
          <Icon name="people" size={20} />
        </button>
      </header>
      <StreamStage />
      <MessageList
        room={room}
        items={items}
        onOpen={setViewing}
        onAtEnd={setAtBottom}
        onNearTop={() => wantOlder && void loadOlder()}
        head={
          <>
            {thread?.loaded && !thread.more && (
              <div className={c("beginning")}>
                <div className={c("mark")}>
                  <Icon name="hash" size={26} />
                </div>
                <h2>Welcome to #{channel.name}</h2>
                <p>This is the start of the channel. Only members of {room.name} can read it.</p>
              </div>
            )}
            {thread?.loading && <div className={c("loading")}>Loading…</div>}
            {thread?.error && !thread.loading && (
              <div className={c("loading")} role="alert">
                Messages could not be loaded: {thread.error}{" "}
                <button type="button" className={c("small")} onClick={() => void loadOlder()}>
                  Try again
                </button>
              </div>
            )}
            {/* Also the way on when what is loaded does not fill the window, so there is
                nothing to scroll: every message so far was from someone ignored, say. */}
            {wantOlder && (
              <div className={c("loading")}>
                <button type="button" className={c("ghost small")} onClick={() => void loadOlder()}>
                  Load older messages
                </button>
              </div>
            )}
          </>
        }
      />
      <Composer ref={composer} room={room.id} channel={channel.id} name={channel.name} />
      {viewing && <Lightbox room={room.id} hash={viewing} onClose={() => setViewing(null)} />}
    </main>
  );
}
