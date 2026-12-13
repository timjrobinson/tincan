import { useState } from "react";
import { invoke } from "../api/core";
import { clip, MAX_NAME_LEN } from "../limits";
import { useStore } from "../state";
import { useAction } from "../ui/hooks";

/// The person's display name being edited: on the first screen and in Settings, which
/// lay it out differently but mean the same thing by "valid" and "saved".
export function useNameForm() {
  const current = useStore((s) => s.me.name) ?? "";
  const [name, setName] = useState(current);
  const { busy, error, go } = useAction();
  const wanted = name.trim();
  return {
    name,
    setName: (value: string) => setName(clip(value, MAX_NAME_LEN)),
    busy,
    error,
    /// There is something to save.
    ready: wanted !== "" && wanted !== current && !busy,
    save: () => go(() => invoke("set_name", { name: wanted })),
  };
}
