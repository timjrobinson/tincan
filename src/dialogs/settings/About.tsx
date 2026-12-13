import { useState } from "react";
import { checkUpdate } from "../../api/shell";
import { InstallButton } from "../../ui/InstallButton";
import { useStore } from "../../state";
import { useAction } from "../../ui/hooks";
import { FormError } from "../../ui/Modal";
import { c } from "../classes";

/// The version, and updates. Not in the browser dev client, which has no installer.
export function About() {
  const app = useStore((s) => s.app);
  const [upToDate, setUpToDate] = useState(false);
  const { busy, error, go } = useAction();
  if (!app) return null;
  const check = () => {
    setUpToDate(false);
    // A new version, once downloaded, shows up through the store.
    void go(async () => setUpToDate((await checkUpdate()) === null));
  };
  return (
    <section>
      <h3>About</h3>
      <div className={c("row")}>
        <span>
          Tincan {app.version}
          {app.update_ready
            ? ` · version ${app.update_ready} is ready`
            : upToDate
              ? " · up to date"
              : !app.updates
                ? " · development build, no updates"
                : ""}
        </span>
        {app.update_ready ? (
          <InstallButton />
        ) : (
          app.updates && (
            <button type="button" className={c("small")} onClick={check} disabled={busy}>
              {busy ? "Checking…" : "Check for updates"}
            </button>
          )
        )}
      </div>
      <FormError error={error} />
    </section>
  );
}
