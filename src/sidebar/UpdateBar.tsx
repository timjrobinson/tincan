import { useStore } from "../state";
import { InstallButton } from "../ui/InstallButton";

export function UpdateBar() {
  const ready = useStore((s) => s.app?.update_ready);
  if (!ready) return null;
  return (
    <div className="update-bar">
      <span>Version {ready} is ready</span>
      <InstallButton />
    </div>
  );
}
