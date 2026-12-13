import { useDialog } from "../ui/dialog-context";
import { inTauri } from "../api/core";
import type { Room } from "../api/types";
import { currentChannel, isUnread, run, selectChannel, shallow, useStore } from "../state";
import { Avatar } from "../ui/Avatar";
import { namesIn } from "../ui/format";
import { Icon } from "../ui/Icon";
import { Who } from "../ui/Who";
import { LiveMenu, VoiceVolume } from "./LiveMenu";

/// A chatroom's text channels, then its voice channels with who is in each.
export function Channels({ room }: { room: Room }) {
  const current = useStore(currentChannel);
  const voice = useStore((s) => s.voice);
  const speaking = useStore((s) => s.speaking);
  const me = useStore((s) => s.me.id);
  const ignored = useStore((s) => s.settings.ignored);
  const unread = useStore(
    (s) => room.channels.filter((c) => c.kind === "text" && isUnread(s, room.id, c.id)).map((c) => c.id),
    shallow,
  );
  const openDialog = useDialog();
  const nameOf = namesIn(room);
  const section = (kind: "text" | "voice", label: string) => (
    <div className="section-title">
      <span>{label}</span>
      {room.mine && (
        <button
          type="button"
          className="ghost icon-btn small"
          onClick={() => openDialog({ kind: "channel", room: room.id, channelKind: kind })}
          aria-label={`Add ${kind} channel`}
          data-tip={`Add ${kind} channel`}
        >
          <Icon name="plus" size={14} />
        </button>
      )}
    </div>
  );
  return (
    <>
      {section("text", "Text channels")}
      {room.channels
        .filter((c) => c.kind === "text")
        .map((c) => {
          const marked = unread.includes(c.id) && c.id !== current;
          return (
            <button
              type="button"
              key={c.id}
              className={`channel${c.id === current ? " active" : ""}${marked ? " unread" : ""}`}
              aria-current={c.id === current}
              onClick={() => selectChannel(room.id, c.id)}
            >
              <Icon name="hash" size={17} />
              <span>{c.name}</span>
              {marked && <span className="sr-only">, unread</span>}
            </button>
          );
        })}
      {section("voice", "Voice channels")}
      {room.channels
        .filter((c) => c.kind === "voice")
        .map((c) => {
          const here = voice?.room === room.id && voice.channel === c.id;
          const people = room.voice.filter((v) => v.channel === c.id);
          return (
            <div key={c.id}>
              <button
                type="button"
                className={`channel${here ? " active" : ""}`}
                onClick={() => !here && run("voice_join", { room: room.id, channel: c.id })}
                data-tip={here ? "You are in this channel" : "Join voice channel"}
              >
                <Icon name="speaker" size={17} />
                <span>{c.name}</span>
              </button>
              {people.length > 0 && (
                <ul className="voice-people">
                  {people.map((p) => {
                    const name = nameOf(p.member);
                    const who = (
                      <>
                        <Avatar id={p.member} name={name} size={22} speaking={!!speaking[p.id] && !p.muted} />
                        <span>{name}</span>
                      </>
                    );
                    return (
                      <li key={p.id}>
                        {p.stream !== null ? (
                          // No key picture on resting here: it would cover the menu.
                          <LiveMenu room={room.id} person={p} name={name} here={here}>
                            {who}
                          </LiveMenu>
                        ) : (
                          <Who id={p.member} name={name} className="voice-who">
                            {who}
                          </Who>
                        )}
                        {p.muted && <Icon name="mic-off" size={14} />}
                        {inTauri && p.member !== me && !ignored.includes(p.member) && (
                          <VoiceVolume person={p.member} name={name} />
                        )}
                      </li>
                    );
                  })}
                </ul>
              )}
            </div>
          );
        })}
    </>
  );
}
