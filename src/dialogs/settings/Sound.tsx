import { useEffect, useState } from "react";
import { audioDevices } from "../../api/shell";
import type { AudioDevice, AudioDevices } from "../../api/types";
import { updateSettings, useStore } from "../../state";
import { Picker } from "../../ui/Picker";
import { c } from "../classes";

/// What voice is played on and which microphone it uses. Asked of the system each time
/// Settings opens, so a headset plugged in since then is there.
export function SoundSettings() {
  const out = useStore((s) => s.settings.audio_out);
  const mic = useStore((s) => s.settings.audio_in);
  const [found, setFound] = useState<AudioDevices | null>(null);
  useEffect(() => {
    let live = true;
    audioDevices()
      .then((list) => live && setFound(list))
      .catch(() => live && setFound({ inputs: [], outputs: [] }));
    return () => {
      live = false;
    };
  }, []);
  const options = (devices: AudioDevice[], chosen: string): [string, string][] => [
    ["", "System default"],
    ...devices.map((d): [string, string] => [d.id, d.name]),
    // Unplugged, perhaps. It is kept, and used again when it is back.
    ...(chosen && !devices.some((d) => d.id === chosen)
      ? [[chosen, "Not connected (using the default)"] as [string, string]]
      : []),
  ];
  return (
    <section>
      <h3>Sound</h3>
      <div className={c("row")}>
        <span>Play voice on</span>
        <Picker
          label="Play voice on"
          value={out}
          options={options(found?.outputs ?? [], found ? out : "")}
          disabled={!found}
          onChange={(audio_out) => updateSettings({ audio_out })}
        />
      </div>
      <div className={c("row")}>
        <span>Microphone</span>
        <Picker
          label="Microphone"
          value={mic}
          options={options(found?.inputs ?? [], found ? mic : "")}
          disabled={!found}
          onChange={(audio_in) => updateSettings({ audio_in })}
        />
      </div>
      <p className={c("note")}>
        Only Tincan's voice goes here. Games and everything else stay where the system sends
        them. To set how loud one person is, use the sliders button beside their name in a voice
        channel.
      </p>
    </section>
  );
}
