import { useEffect, useRef, useState } from "react";
import { inTauri, streamUnwatch, streamWatch } from "./api";
import { stopWatching, toast, useStore } from "./store";
import { Icon, shortId } from "./ui";

/// The codec name a decoder is set up with, read from the stream's own parameters (the
/// first NAL unit of type 7 in a key frame): profile, constraints and level.
function codecOf(data: Uint8Array): string | null {
  for (let i = 0; i + 7 < data.length && i < 4096; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) {
      const hex = (n: number) => n.toString(16).padStart(2, "0");
      return `avc1.${hex(data[i + 4])}${hex(data[i + 5])}${hex(data[i + 6])}`;
    }
  }
  return null;
}

type Phase = "waiting" | "playing" | "unsupported" | "failed";

/// Someone's screen, above the conversation. Decoded here, by the web view.
export function StreamStage() {
  const watching = useStore((s) => s.watching);
  if (!watching) return null;
  return <Stage key={`${watching.room}:${watching.device}`} room={watching.room} device={watching.device} />;
}

function Stage({ room, device }: { room: string; device: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [phase, setPhase] = useState<Phase>("waiting");
  const [big, setBig] = useState(false);
  const who = useStore((s) => {
    const r = s.rooms[room];
    const p = r?.voice.find((v) => v.id === device);
    const name = r?.members.find((m) => m.id === p?.member)?.name ?? shortId(p?.member ?? device);
    return `${name}\n${p?.stream ?? ""}`;
  });
  const [name, title] = who.split("\n");

  useEffect(() => {
    if (!inTauri || typeof VideoDecoder === "undefined") {
      setPhase("unsupported");
      return;
    }
    let live = true;
    let decoder: VideoDecoder | null = null;
    // Goes up each time watching starts over, so that frames still arriving from before
    // are not fed to the new decoder.
    let round = 0;
    let restarts = 0;
    let lastRestart = 0;

    const draw = (frame: VideoFrame) => {
      const el = canvas.current;
      if (live && el) {
        if (el.width !== frame.displayWidth || el.height !== frame.displayHeight) {
          el.width = frame.displayWidth;
          el.height = frame.displayHeight;
        }
        el.getContext("2d")?.drawImage(frame, 0, 0);
        setPhase("playing");
      }
      frame.close();
    };

    const begin = () => {
      const mine = ++round;
      decoder = null;
      const fail = () => {
        if (live && mine === round) restart();
      };
      streamWatch(room, device, (buffer) => {
        if (!live || mine !== round || buffer.byteLength < 10) return;
        const key = (new DataView(buffer).getUint8(0) & 1) === 1;
        const timestamp = Number(new DataView(buffer).getBigUint64(1, true));
        const data = new Uint8Array(buffer, 9);
        try {
          if (!decoder) {
            // Nothing can be made of what comes before the first key frame.
            const codec = key ? codecOf(data) : null;
            if (!codec) return;
            decoder = new VideoDecoder({ output: draw, error: fail });
            decoder.configure({ codec, optimizeForLatency: true });
          }
          // Decoding is not keeping up: start again from a fresh key frame rather than
          // show the screen ever further behind.
          if (decoder.decodeQueueSize > 30) return fail();
          decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp, data }));
        } catch {
          fail();
        }
      }).catch((err) => {
        if (!live || mine !== round) return;
        toast(err instanceof Error ? err.message : String(err));
        stopWatching();
      });
    };

    const restart = () => {
      try {
        decoder?.close();
      } catch {
        // Already closed by its own error.
      }
      const now = Date.now();
      restarts = now - lastRestart > 30_000 ? 1 : restarts + 1;
      lastRestart = now;
      if (restarts > 4) {
        round++;
        void streamUnwatch();
        setPhase("failed");
        return;
      }
      setTimeout(() => live && begin(), 300 * restarts);
    };

    begin();
    return () => {
      live = false;
      round++;
      try {
        decoder?.close();
      } catch {
        // Already closed.
      }
      void streamUnwatch().catch(() => {});
    };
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
    <section className={`stage${big ? " big" : ""}`} aria-label={`${name}'s stream`}>
      <canvas ref={canvas} onDoubleClick={() => setBig(!big)} />
      {note && <p className="stage-note">{note}</p>}
      <div className="stage-bar">
        <span className="live-badge">Live</span>
        <span className="stage-title">
          <strong>{name}</strong>
          {title && <span>{title}</span>}
        </span>
        <button
          className="ghost icon-btn"
          onClick={() => setBig(!big)}
          aria-label={big ? "Leave full screen" : "Full screen"}
          data-tip={big ? "Leave full screen" : "Full screen"}
        >
          <Icon name={big ? "shrink" : "expand"} size={18} />
        </button>
        <button
          className="ghost icon-btn"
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
