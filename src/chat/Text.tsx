import { openExternal } from "../api/shell";
import { errorText } from "../api/core";
import { toast } from "../state";
import { isLong, linkify, shorten, tidy } from "./linkify";
import { c } from "./classes";

function follow(e: React.MouseEvent, url: string) {
  // The window must never go anywhere itself, whichever button was pressed.
  e.preventDefault();
  // The right button is for the menu, not for opening.
  if (e.button > 1) return;
  openExternal(url).catch((err) => toast(`That link could not be opened: ${errorText(err)}`));
}

/// The words of a message. A long one is cut short until asked for; whether it has been
/// is the list's to remember, since this is not drawn while it is off screen.
export function Text({ text, expanded, onToggle }: { text: string; expanded: boolean; onToggle: () => void }) {
  const clean = tidy(text);
  const long = isLong(clean);
  const whole = linkify(clean);
  const parts = long && !expanded ? shorten(whole) : whole;
  return (
    <div className={c("text")}>
      {parts.map((p, i) =>
        p.url ? (
          <a key={i} href={p.url} onClick={(e) => follow(e, p.url!)} onAuxClick={(e) => follow(e, p.url!)}>
            {p.text}
          </a>
        ) : (
          p.text
        ),
      )}
      {long && (
        <button type="button" className={c("ghost small show-more")} onClick={onToggle}>
          {expanded ? "Show less" : "Show more"}
        </button>
      )}
    </div>
  );
}
