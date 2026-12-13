import { updateSettings, useStore } from "../../state";
import { Picker } from "../../ui/Picker";
import { c } from "../classes";

/// How this computer shows its screen. Only where it can.
export function ScreenSettings() {
  const height = useStore((s) => s.settings.stream_height);
  const fps = useStore((s) => s.settings.stream_fps);
  const supported = useStore((s) => s.screens.supported);
  if (!supported) return null;
  return (
    <section>
      <h3>Showing your screen</h3>
      <div className={c("row")}>
        <span>Picture size</span>
        <Picker
          label="Picture size"
          value={height}
          options={[
            [0, "Automatic"],
            [720, "Up to 720p"],
            [1080, "Up to 1080p"],
            [1440, "Up to 1440p"],
            [2160, "Up to 4K"],
          ]}
          onChange={(stream_height) => updateSettings({ stream_height })}
        />
      </div>
      <div className={c("row")}>
        <span>Frames a second</span>
        <Picker
          label="Frames a second"
          value={fps}
          options={[
            [30, "30"],
            [60, "60"],
          ]}
          onChange={(stream_fps) => updateSettings({ stream_fps })}
        />
      </div>
      <p className={c("note")}>
        Your screen is sent at its own size unless it is larger than this. Automatic is up to
        4K where the graphics card does the encoding (NVIDIA or AMD), which takes little of
        your processor at any size, and up to 1440p otherwise, where a larger picture and
        more frames take more of it while you play. Either way it takes your connection:
        about 6 Mbit/s for 1080p at 60, 9 for 1440p, 17 for 4K, to each person watching.
        Nothing is sent while nobody watches. Changes apply the next time you start.
      </p>
    </section>
  );
}
