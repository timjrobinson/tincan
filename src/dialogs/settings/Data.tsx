import { setIgnored, shallow, updateSettings, useStore } from "../../state";
import { nameAnywhere } from "../../ui/format";
import { Picker } from "../../ui/Picker";
import { c } from "../classes";

const KB = 1024;
const MB = 1024 * KB;
/// With data saver on, the core fetches nothing larger than this by itself whatever is
/// chosen (`Settings::policy`).
const SAVER_LIMIT = 256 * KB;
const AUTO_IMAGES: [number, string][] = [
  [8 * MB, "All of them"],
  [MB, "Up to 1 MB"],
  [SAVER_LIMIT, "Up to 256 KB"],
  [0, "None"],
];
const STORAGE: [number, string][] = [
  [500, "500 MB"],
  [2048, "2 GB"],
  [10240, "10 GB"],
];

export function DataSettings() {
  const saver = useStore((s) => s.settings.data_saver);
  const autoBytes = useStore((s) => s.settings.auto_image_bytes);
  const cacheMb = useStore((s) => s.settings.image_cache_mb);
  const ignored = useStore((s) => s.settings.ignored);
  const names = useStore((s) => ignored.map((id) => nameAnywhere(s.rooms, id)), shallow);
  return (
    <>
      <section>
        <h3>Data</h3>
        <label className={c("check")}>
          <input
            type="checkbox"
            checked={saver}
            onChange={(e) => updateSettings({ data_saver: e.target.checked })}
          />
          <span>
            Data saver
            <small>
              For mobile data or a slow connection. Only the chatroom you are looking at stays
              connected, with a few connections rather than one to everybody; the others check in
              every quarter of an hour. Pictures over 256 KB wait until you tap them.
            </small>
          </span>
        </label>
        <div className={c("row")}>
          <span>Download pictures by themselves</span>
          {/* With data saver on, only what it allows is on offer; the choice made without
              it is kept, and comes back when it is switched off. */}
          <Picker
            label="Download pictures by themselves"
            value={saver ? Math.min(autoBytes, SAVER_LIMIT) : autoBytes}
            options={saver ? AUTO_IMAGES.filter(([bytes]) => bytes <= SAVER_LIMIT) : AUTO_IMAGES}
            onChange={(auto_image_bytes) => updateSettings({ auto_image_bytes })}
          />
        </div>
        <div className={c("row")}>
          <span>Space for pictures, oldest cleared first</span>
          <Picker
            label="Space for pictures"
            value={cacheMb}
            options={STORAGE}
            onChange={(image_cache_mb) => updateSettings({ image_cache_mb })}
          />
        </div>
      </section>
      {ignored.length > 0 && (
        <section>
          <h3>Ignored people</h3>
          {ignored.map((id, i) => (
            <div className={c("row")} key={id}>
              <span>{names[i]}</span>
              <button type="button" className={c("small")} onClick={() => setIgnored(id, false)}>
                Stop ignoring
              </button>
            </div>
          ))}
        </section>
      )}
    </>
  );
}
