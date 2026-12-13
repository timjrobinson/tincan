import { useState } from "react";
import { errorCode, invoke } from "../api/core";
import { useAction } from "../ui/hooks";
import { Icon } from "../ui/Icon";
import { FormError } from "../ui/Modal";
import { c } from "./classes";

/// Shown instead of the app while a password is set and has not been given. Nothing of the
/// core runs until it has: there is no state to show and no events to listen for.
export function Lock() {
  const [password, setPassword] = useState("");
  const { busy, error, go } = useAction();
  return (
    <div className={c("splash")}>
      <div className={c("welcome")}>
        <div className={c("mark")}>
          <Icon name="lock" size={26} />
        </div>
        <h1>Tincan is locked</h1>
        <p>Enter the password you set on this device.</p>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void go(async () => {
              try {
                await invoke("unlock", { password });
              } catch (err) {
                if (errorCode(err) === "bad_password") throw new Error("That is not the password.", { cause: err });
                throw err;
              }
              // Start again from the top, now with a core to talk to.
              location.reload();
              // Stay busy until the page is gone.
              await new Promise(() => {});
            });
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
          <button className={c("primary")} disabled={busy || !password}>
            {busy ? "Unlocking…" : "Unlock"}
          </button>
        </form>
        <FormError error={error} />
      </div>
    </div>
  );
}
