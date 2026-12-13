import { useState } from "react";
import { invoke } from "../api/core";
import { useAction } from "../ui/hooks";
import { FormError } from "../ui/Modal";

/// Where a new device types the code another one is showing.
export function LinkForm() {
  const [code, setCode] = useState("");
  const { busy, error, go } = useAction();
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        // On success the profile arrives and this screen goes away by itself.
        void go(() => invoke("link_join", { code: code.replace(/\s+/g, "") }));
      }}
    >
      <label>
        Device code
        <input
          className="mono"
          value={code}
          onChange={(e) => setCode(e.target.value)}
          placeholder="Paste the code from your other device"
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          autoFocus
        />
      </label>
      <FormError error={error} />
      <div className="actions">
        <button className="primary" disabled={busy || !code.trim()}>
          {busy ? "Linking…" : "Link this device"}
        </button>
      </div>
    </form>
  );
}
