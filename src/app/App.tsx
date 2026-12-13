import { useState } from "react";
import { Dialogs } from "../dialogs/Dialogs";
import { useStore } from "../state";
import { Tips } from "../ui/Tips";
import { DialogContext, type Dialog } from "../ui/dialog-context";
import { Shell } from "./Shell";
import { Welcome } from "./Welcome";
import { c } from "./classes";

export function App() {
  const ready = useStore((s) => s.ready);
  const failed = useStore((s) => s.failed);
  const name = useStore((s) => s.me.name);
  const toasts = useStore((s) => s.toasts);
  const [dialog, setDialog] = useState<Dialog | null>(null);

  let body;
  if (failed) {
    body = (
      <div className={c("splash")}>
        <h1>Tincan could not start</h1>
        <p>{failed}</p>
        <button type="button" onClick={() => location.reload()}>
          Try again
        </button>
      </div>
    );
  } else if (!ready) {
    body = (
      <div className={c("splash")}>
        <div className={c("pulse")} />
        <p>Connecting to the network…</p>
      </div>
    );
  } else if (!name) {
    body = <Welcome />;
  } else {
    body = <Shell />;
  }

  return (
    // `setDialog` never changes, so nothing below re-renders for the context's sake.
    <DialogContext.Provider value={setDialog}>
      {body}
      {ready && name && <Dialogs dialog={dialog} />}
      <Tips />
      <div className={c("toasts")} role="status">
        {toasts.map((t) => (
          <div key={t.id} className={c(`toast ${t.kind}`)}>
            {t.text}
          </div>
        ))}
      </div>
    </DialogContext.Provider>
  );
}
