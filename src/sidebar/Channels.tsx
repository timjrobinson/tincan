import { useDialog } from "../ui/dialog-context";
import { inTauri } from "../api/core";
import type { Room } from "../api/types";
import { currentChannel, isUnread, run, selectChannel, shallow, useStore } from "../state";
import { Avatar } from "../ui/Avatar";
import { namesIn } from "../ui/format";
import { Icon } from "../ui/Icon";
import { Who } from "../ui/Who";
import { LiveMenu, VoiceVolume } from "./LiveMenu";
import { c } from "./classes";

/// A chatroom's text channels, then its voice channels with who is in each.
export function Channels({ room }: { room: Room }) {
  const current = useStore(currentChannel);
  const voice = useStore((s) => s.voice);
  const speaking = useStore((s) => s.speaking);
  const me = useStore((s) => s.me.id);
  const ignored = useStore((s) => s.settings.ignored);
  const unread = useStore(
    (s) => room.channels.filter((ch) => ch.kind === "text" && isUnread(s, room.id, ch.id)).map((ch) => ch.id),
    shallow,
  );
  const openDialog = useDialog();
  const nameOf = namesIn(room);
  const section = (kind: "text" | "voice", label: string) => (
    <div className={c("section-title")}>
      <span>{label}</span>
      {room.mine && (
        <button
          type="button"
          className={c("ghost icon-btn small")}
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
        .filter((ch) => ch.kind === "text")
        .map((ch) => {
          const marked = unread.includes(ch.id) && ch.id !== current;
          return (
            <button
              type="button"
              key={ch.id}
              className={c(`channel${ch.id === current ? " active" : ""}${marked ? " unread" : ""}`)}
              aria-current={ch.id === current}
              onClick={() => selectChannel(room.id, ch.id)}
            >
              <Icon name="hash" size={17} />
              <span>{ch.name}</span>
              {marked && <span className={c("sr-only")}>, unread</span>}
            </button>
          );
        })}
      {section("voice", "Voice channels")}
      {room.channels
        .filter((ch) => ch.kind === "voice")
        .map((ch) => {
          const here = voice?.room === room.id && voice.channel === ch.id;
          const people = room.voice.filter((v) => v.channel === ch.id);
          return (
            <div key={ch.id}>
              <button
                type="button"
                className={c(`channel${here ? " active" : ""}`)}
                onClick={() => !here && run("voice_join", { room: room.id, channel: ch.id })}
                data-tip={here ? "You are in this channel" : "Join voice channel"}
              >
                <Icon name="speaker" size={17} />
                <span>{ch.name}</span>
              </button>
              {people.length > 0 && (
                <ul className={c("voice-people")}>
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
                          <Who id={p.member} name={name} className={c("voice-who")}>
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
