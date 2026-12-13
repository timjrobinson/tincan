import { useStore } from "../state";
import { InstallButton } from "../ui/InstallButton";
import { c } from "./classes";

export function UpdateBar() {
  const ready = useStore((s) => s.app?.update_ready);
  if (!ready) return null;
  return (
    <div className={c("update-bar")}>
      <span>Version {ready} is ready</span>
      <InstallButton />
    </div>
  );
}
