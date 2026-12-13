import { installWaitingUpdate, useStore } from "../state";
import { c } from "./classes";

/// The button that installs a downloaded update. Shown here and in Settings; both go
/// through the one action, so pressing either while it runs does nothing more.
export function InstallButton() {
  const installing = useStore((s) => s.installing);
  return (
    <button type="button" className={c("primary small")} disabled={installing} onClick={() => void installWaitingUpdate()}>
      {installing ? "Restarting…" : "Restart to update"}
    </button>
  );
}
