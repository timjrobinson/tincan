import { useEffect, useRef, useState } from "react";
import { setVolume, useStore } from "../state";
import { c } from "./classes";

/// How long after the slider last moved its value is sent, if it has not been let go of.
const SETTLE_MS = 250;

/// How loud one person is in voice, on this device only. While it is being dragged the
/// number follows the hand; it is saved when let go of (or when it has rested a moment),
/// not at every step, and otherwise shows what is saved.
export function Volume({ person }: { person: string }) {
  const saved = useStore((s) => s.settings.volumes[person] ?? 100);
  const [dragging, setDragging] = useState<number | null>(null);
  const timer = useRef<number>(undefined);
  /// What the timer is waiting to save, if it is running.
  const waiting = useRef<number | null>(null);
  const volume = dragging ?? saved;
  // Closed before it had rested: what was chosen is still saved.
  useEffect(
    () => () => {
      window.clearTimeout(timer.current);
      if (waiting.current !== null) void setVolume(person, waiting.current);
    },
    [person],
  );
  const commit = (value: number) => {
    window.clearTimeout(timer.current);
    waiting.current = null;
    void setVolume(person, value).then(() => setDragging((now) => (now === value ? null : now)));
  };
  return (
    <label className={c("volume")}>
      <span>
        Voice volume <output>{volume}%</output>
      </span>
      <input
        type="range"
        min={0}
        max={200}
        step={10}
        value={volume}
        onChange={(e) => {
          const next = Number(e.target.value);
          setDragging(next);
          window.clearTimeout(timer.current);
          waiting.current = next;
          timer.current = window.setTimeout(() => commit(next), SETTLE_MS);
        }}
        onPointerUp={() => dragging !== null && commit(dragging)}
        onKeyUp={() => dragging !== null && commit(dragging)}
        onBlur={() => dragging !== null && commit(dragging)}
      />
      {volume !== 100 && (
        <button
          type="button"
          className={c("small")}
          onClick={() => {
            setDragging(100);
            commit(100);
          }}
        >
          Back to normal
        </button>
      )}
    </label>
  );
}
