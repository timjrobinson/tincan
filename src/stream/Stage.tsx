import { useEffect, useRef, useState } from "react";
import { errorText, inTauri } from "../api/core";
import { streamUnwatch, streamWatch } from "../api/shell";
import { newWatch, shallow, stopWatching, toast, useStore } from "../state";
import { shortId } from "../ui/format";
import { Icon } from "../ui/Icon";
import { createPlayer, type Phase } from "./player";
import { c } from "./classes";

/// Someone's screen, above the conversation. Decoded here, by the web view.
export function StreamStage() {
  const watching = useStore((s) => s.watching);
  if (!watching) return null;
  return <Stage key={`${watching.room}:${watching.device}`} room={watching.room} device={watching.device} />;
}

const canPlay = inTauri && typeof VideoDecoder !== "undefined";

function Stage({ room, device }: { room: string; device: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [phase, setPhase] = useState<Phase | "unsupported">(canPlay ? "waiting" : "unsupported");
  const [big, setBig] = useState(false);
  const { name, title } = useStore((s) => {
    const r = s.rooms[room];
    const p = r?.voice.find((v) => v.id === device);
    return {
      name: r?.members.find((m) => m.id === p?.member)?.name ?? shortId(p?.member ?? device),
      title: p?.stream ?? "",
    };
  }, shallow);

  useEffect(() => {
    if (!canPlay) return;
    const player = createPlayer<VideoFrame>({
      watch: (id, onFrame) => streamWatch(room, device, id, onFrame),
      unwatch: (id) => void streamUnwatch(id).catch(() => {}),
      newId: newWatch,
      makeDecoder(output, error) {
        const decoder = new VideoDecoder({ output, error });
        return {
          configure: (config) => decoder.configure(config),
          decode: (chunk) => decoder.decode(new EncodedVideoChunk(chunk)),
          close: () => decoder.close(),
          get decodeQueueSize() {
            return decoder.decodeQueueSize;
          },
        };
      },
      draw(frame) {
        const el = canvas.current;
        if (el) {
          if (el.width !== frame.displayWidth || el.height !== frame.displayHeight) {
            el.width = frame.displayWidth;
            el.height = frame.displayHeight;
          }
          el.getContext("2d")?.drawImage(frame, 0, 0);
        }
        frame.close();
      },
      discard: (frame) => frame.close(),
      onPhase: setPhase,
      onRefused(err) {
        toast(errorText(err));
        stopWatching();
      },
      now: () => Date.now(),
      setTimer: (fn, ms) => window.setTimeout(fn, ms),
      clearTimer: (timer) => window.clearTimeout(timer as number | undefined),
    });
    return player.stop;
  }, [room, device]);

  // Filling the screen takes the window with it, and gives it back as it was.
  useEffect(() => {
    if (!big) return;
    let undo = () => {};
    let over = false;
    if (inTauri) {
      void import("@tauri-apps/api/window").then(async ({ getCurrentWindow }) => {
        const win = getCurrentWindow();
        try {
          if (over || (await win.isFullscreen())) return;
          await win.setFullscreen(true);
          undo = () => void win.setFullscreen(false).catch(() => {});
          if (over) undo();
        } catch {
          // The stream still fills the window.
        }
      });
    }
    const key = (e: KeyboardEvent) => e.key === "Escape" && setBig(false);
    window.addEventListener("keydown", key);
    return () => {
      over = true;
      undo();
      window.removeEventListener("keydown", key);
    };
  }, [big]);

  const note = {
    waiting: "Connecting to the stream…",
    playing: null,
    unsupported: inTauri
      ? "This device cannot play streams: its web view has no video decoder."
      : "Streams only play in the Tincan app, not in the browser dev client.",
    failed: "The stream could not be played here.",
  }[phase];

  return (
    <section className={c(`stage${big ? " big" : ""}`)} aria-label={`${name}'s stream`}>
      <canvas ref={canvas} onDoubleClick={() => setBig(!big)} />
      {note && <p className={c("stage-note")}>{note}</p>}
      <div className={c("stage-bar")}>
        <span className={c("live-badge")}>Live</span>
        <span className={c("stage-title")}>
          <strong>{name}</strong>
          {title && <span>{title}</span>}
        </span>
        <button
          type="button"
          className={c("ghost icon-btn")}
          onClick={() => setBig(!big)}
          aria-label={big ? "Leave full screen" : "Full screen"}
          data-tip={big ? "Leave full screen" : "Full screen"}
        >
          <Icon name={big ? "shrink" : "expand"} size={18} />
        </button>
        <button
          type="button"
          className={c("ghost icon-btn")}
          onClick={stopWatching}
          aria-label="Stop watching"
          data-tip="Stop watching"
        >
          <Icon name="x" size={18} />
        </button>
      </div>
    </section>
  );
}
