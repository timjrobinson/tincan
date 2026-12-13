import { useState } from "react";
import { openExternal } from "../api/shell";
import { errorText } from "../api/core";
import { toast } from "../state";
import { isLong, linkify, shorten, tidy } from "./linkify";

function follow(e: React.MouseEvent, url: string) {
  // The window must never go anywhere itself, whichever button was pressed.
  e.preventDefault();
  openExternal(url).catch((err) => toast(`That link could not be opened: ${errorText(err)}`));
}

/// The words of a message.
export function Text({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false);
  const clean = tidy(text);
  const long = isLong(clean);
  const whole = linkify(clean);
  const parts = long && !expanded ? shorten(whole) : whole;
  return (
    <div className="text">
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
        <button type="button" className="ghost small show-more" onClick={() => setExpanded(!expanded)}>
          {expanded ? "Show less" : "Show more"}
        </button>
      )}
    </div>
  );
}
