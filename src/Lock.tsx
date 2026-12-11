import { useState } from "react";
import { invoke } from "./api";
import { Icon } from "./ui";

/// Shown instead of the app while a password is set and has not been given. Nothing of the
/// core runs until it has: there is no state to show and no events to listen for.
export function Lock() {
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <div className="splash">
      <div className="welcome">
        <div className="mark">
          <Icon name="lock" size={26} />
        </div>
        <h1>Tincan is locked</h1>
        <p>Enter the password you set on this device.</p>
        <form
          onSubmit={async (e) => {
            e.preventDefault();
            setBusy(true);
            setError(null);
            try {
              await invoke("unlock", { password });
              // Start again from the top, now with a core to talk to.
              location.reload();
            } catch (err) {
              setError(err instanceof Error ? err.message : String(err));
              setBusy(false);
            }
          }}
        >
          <input
            type="password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            aria-label="Password"
            autoComplete="current-password"
            autoFocus
          />
          <button className="primary" disabled={busy || !password}>
            {busy ? "Unlocking…" : "Unlock"}
          </button>
        </form>
        {error && <p className="lock-error">{error}</p>}
      </div>
    </div>
  );
}
