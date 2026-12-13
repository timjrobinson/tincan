import type { ReactNode } from "react";
import { inTauri } from "../api/core";
import type { VoiceParticipant } from "../api/types";
import { stopShowing, stopWatching, useStore, watchStream } from "../state";
import { useMenu } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { Volume } from "../ui/Volume";
import { c } from "./classes";

/// Someone in a voice channel who is showing their screen: their name opens what can be
/// done about it.
export function LiveMenu({
  room,
  person,
  name,
  here,
  children,
}: {
  room: string;
  person: VoiceParticipant;
  name: string;
  here: boolean;
  children: ReactNode;
}) {
  const menu = useMenu();
  const mine = useStore((s) => s.me.device === person.id);
  const watching = useStore((s) => s.watching?.device === person.id);
  return (
    <div className={c("live-menu")} ref={menu.root}>
      <button
        type="button"
        className={c("live-name")}
        aria-haspopup="menu"
        aria-label={`${name} is showing their screen`}
        {...menu.trigger}
      >
        {children}
        <span className={c("live-badge")}>Live</span>
      </button>
      {menu.open && (
        <div className={c("menu")} role="menu" {...menu.list}>
          {person.stream && <p className={c("menu-note")}>{person.stream}</p>}
          {mine ? (
            <button type="button" role="menuitem" onClick={menu.pick(() => void stopShowing())}>
              Stop showing your screen
            </button>
          ) : watching ? (
            <button type="button" role="menuitem" onClick={menu.pick(stopWatching)}>
              Stop watching
            </button>
          ) : here && inTauri ? (
            <button type="button" role="menuitem" onClick={menu.pick(() => watchStream(room, person.id))}>
              Watch stream
            </button>
          ) : (
            <p className={c("menu-note")}>
              {inTauri ? "Join this voice channel to watch." : "Streams only play in the Tincan app."}
            </p>
          )}
        </div>
      )}
    </div>
  );
}

/// The volume of one person in a voice channel, next to their name where it is looked for.
export function VoiceVolume({ person, name }: { person: string; name: string }) {
  const menu = useMenu();
  const changed = useStore((s) => (s.settings.volumes[person] ?? 100) !== 100);
  return (
    <div className={c("voice-volume")} ref={menu.root}>
      <button
        type="button"
        className={c(`ghost icon-btn small${changed ? " on" : ""}`)}
        aria-label={`Volume of ${name}`}
        data-tip="Volume"
        {...menu.trigger}
      >
        <Icon name="sliders" size={14} />
      </button>
      {menu.open && (
        <div className={c("menu")} {...menu.list}>
          <Volume person={person} />
        </div>
      )}
    </div>
  );
}
