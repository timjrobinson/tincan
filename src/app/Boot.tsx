import { useEffect, useState } from "react";
import { errorText, invoke } from "../api/core";
import { start } from "../state";
import { App } from "./App";
import { Lock } from "./Lock";
import { c } from "./classes";

type Phase = { at: "asking" } | { at: "locked" } | { at: "open" } | { at: "failed"; why: string };

/// Asks whether a password stands between us and the core, once.
let asked: Promise<boolean> | null = null;
/// The core is connected to once, however often this mounts.
let started = false;

/// What comes before the app: with a password set the core is not running until it has
/// been given, so that is asked first. If the question itself fails (the shell is not
/// answering yet, the dev server is down) that is said, with a way to ask again, rather
/// than going on as if nothing were locked.
export function Boot() {
  const [phase, setPhase] = useState<Phase>({ at: "asking" });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let current = true;
    asked ??= invoke<boolean>("locked");
    asked.then(
      (locked) => {
        if (!current) return;
        if (!locked && !started) {
          started = true;
          void start();
        }
        setPhase({ at: locked ? "locked" : "open" });
      },
      (err) => {
        asked = null;
        if (current) setPhase({ at: "failed", why: errorText(err) });
      },
    );
    return () => {
      current = false;
    };
  }, [attempt]);

  switch (phase.at) {
    case "asking":
      return (
        <div className={c("splash")}>
          <div className={c("pulse")} />
        </div>
      );
    case "failed":
      return (
        <div className={c("splash")}>
          <h1>Tincan is not answering</h1>
          <p>{phase.why}</p>
          <button
            type="button"
            onClick={() => {
              setPhase({ at: "asking" });
              setAttempt((n) => n + 1);
            }}
          >
            Try again
          </button>
        </div>
      );
    case "locked":
      return <Lock />;
    case "open":
      return <App />;
  }
}
