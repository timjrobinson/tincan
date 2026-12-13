import { useDialog } from "../../ui/dialog-context";
import { inTauri } from "../../api/core";
import { setTheme, useStore, type Theme } from "../../state";
import { FormError, Modal } from "../../ui/Modal";
import { useNameForm } from "../useNameForm";
import { About } from "./About";
import { DataSettings } from "./Data";
import { ScreenSettings } from "./Screen";
import { Security } from "./Security";
import { SoundSettings } from "./Sound";
import { c } from "../classes";

function NameSection() {
  const form = useNameForm();
  return (
    <section>
      <h3>Your name</h3>
      <form
        className={c("row")}
        onSubmit={(e) => {
          e.preventDefault();
          if (form.ready) void form.save();
        }}
      >
        <input value={form.name} onChange={(e) => form.setName(e.target.value)} aria-label="Your name" />
        <button className={c("primary")} disabled={!form.ready}>
          Save
        </button>
      </form>
      <FormError error={form.error} />
    </section>
  );
}

function DevicesSection() {
  const open = useDialog();
  const devices = useStore((s) => s.me.devices);
  return (
    <section>
      <h3>Your devices</h3>
      <div className={c("row")}>
        <span>
          {devices > 1
            ? `${devices} devices share this profile`
            : "Use Tincan as the same person on your phone or another computer"}
        </span>
        <button type="button" className={c("small")} onClick={() => open({ kind: "device" })}>
          Add a device
        </button>
      </div>
    </section>
  );
}

function ThemeSection() {
  const theme = useStore((s) => s.theme);
  return (
    <section>
      <h3>Theme</h3>
      <div className={c("segmented")} role="radiogroup" aria-label="Theme">
        {(["dark", "light"] as Theme[]).map((t) => (
          <button type="button" key={t} role="radio" aria-checked={theme === t} onClick={() => setTheme(t)}>
            {t === "dark" ? "Dark" : "Light"}
          </button>
        ))}
      </div>
    </section>
  );
}

export function Settings({ onClose }: { onClose: () => void }) {
  return (
    <Modal title="Settings" onClose={onClose}>
      <div className={c("modal-body settings")}>
        <NameSection />
        <DevicesSection />
        <ThemeSection />
        <Security />
        {inTauri && <SoundSettings />}
        <ScreenSettings />
        <DataSettings />
        <About />
      </div>
    </Modal>
  );
}
