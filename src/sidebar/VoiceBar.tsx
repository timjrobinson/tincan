import { inTauri } from "../api/core";
import { run, showGame, showScreen, stopShowing, useStore } from "../state";
import { namesIn } from "../ui/format";
import { useMenu } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { c } from "./classes";

/// Shown while in a voice channel: where, and the controls for the microphone, for
/// showing a screen and for leaving.
export function VoiceBar() {
  const voice = useStore((s) => s.voice);
  const room = useStore((s) => (s.voice ? s.rooms[s.voice.room] : undefined));
  const screens = useStore((s) => s.screens);
  const menu = useMenu();
  if (!voice || !room) return null;
  const channel = room.channels.find((c) => c.id === voice.channel);
  const showing = voice.stream !== null;
  const game = screens.supported && !showing ? screens.game : null;
  const watchers = voice.viewers.map(namesIn(room));
  const several = screens.sources.length > 1;
  // What is shown is a whole screen, to everyone in this channel. Said where it is asked.
  const to = `everyone in ${channel?.name ?? "this voice channel"}`;
  const { onClick: toggle, ...trigger } = menu.trigger;
  const screenButton = () => {
    if (showing) void stopShowing();
    else if (several) toggle();
    else void showScreen();
  };
  return (
    <div className={c("voice-dock")} ref={menu.root}>
      {game && (
        <button
          type="button"
          className={c("primary small game-offer")}
          onClick={() => void showGame()}
          data-tip={`Shows the whole screen it is on to ${to}`}
        >
          <Icon name="screen" size={16} />
          <span>Stream {game.title}</span>
        </button>
      )}
      {showing && (
        <div className={c("showing")} data-tip={watchers.length ? `Watching: ${watchers.join(", ")}` : undefined}>
          <span className={c("live-badge")}>Live</span>
          <span className={c("showing-title")}>{voice.stream || "Your screen"}</span>
          <span className={c("showing-count")}>
            {watchers.length === 0 ? "Nobody watching" : `${watchers.length} watching`}
          </span>
        </div>
      )}
      {showing && screens.encoding && (
        <p className={c("showing-encoder")} data-tip={`Encoded by ${screens.encoding}`}>
          Encoded by {screens.encoding}
        </p>
      )}
      {menu.open && (
        <div className={c("menu screens")} role="menu" {...menu.list}>
          <p className={c("menu-note")}>Show a whole screen to {to}:</p>
          {screens.sources.map((s) => (
            <button type="button" key={s.id} role="menuitem" onClick={menu.pick(() => void showScreen(s.id))}>
              {s.name} · {s.width}×{s.height}
              {s.primary ? " · main" : ""}
            </button>
          ))}
        </div>
      )}
      <div className={c("voice-bar")}>
        <div className={c("voice-info")}>
          <strong>Voice connected</strong>
          <span>
            {channel?.name} · {room.name}
          </span>
          {!inTauri && <span className={c("hint")}>Presence only: no audio in the browser dev client</span>}
        </div>
        {screens.supported && (
          <button
            type="button"
            className={c(`ghost icon-btn${showing ? " live" : ""}`)}
            {...trigger}
            aria-expanded={several && !showing ? menu.open : undefined}
            onClick={screenButton}
            aria-label={showing ? "Stop showing your screen" : "Show your screen"}
            aria-pressed={showing}
            data-tip={showing ? "Stop showing your screen" : `Show your whole screen to ${to}`}
          >
            <Icon name="screen" />
          </button>
        )}
        <button
          type="button"
          className={c(`ghost icon-btn${voice.muted ? " on" : ""}`)}
          onClick={() => run("voice_set_muted", { muted: !voice.muted })}
          aria-label={voice.muted ? "Unmute" : "Mute"}
          aria-pressed={voice.muted}
          data-tip={voice.muted ? "Unmute" : "Mute"}
        >
          <Icon name={voice.muted ? "mic-off" : "mic"} />
        </button>
        <button
          type="button"
          className={c("ghost icon-btn danger")}
          onClick={() => run("voice_leave")}
          aria-label="Leave voice"
          data-tip="Leave voice"
        >
          <Icon name="hangup" />
        </button>
      </div>
    </div>
  );
}
