import { hueOf, initials } from "./format";
import { c } from "./classes";

export function Avatar({
  id,
  name,
  size = 36,
  speaking,
}: {
  id: string;
  name: string;
  size?: number;
  speaking?: boolean;
}) {
  return (
    <span
      className={c(`avatar${speaking ? " speaking" : ""}`)}
      style={{
        width: size,
        height: size,
        fontSize: Math.round(size * 0.4),
        // Computed from the person's ID, so it cannot be one of the palette's variables.
        background: `hsl(${hueOf(id)} 42% 42%)`,
      }}
      aria-hidden="true"
    >
      {initials(name)}
    </span>
  );
}
