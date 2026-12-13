// FROZEN. The key picture is how people tell a person from someone else using their
// name, so it has to stay the same for the same ID for ever. Changing anything about how
// it is drawn (the bytes it reads, the grid, the colours, the mirroring) changes
// everyone's picture at once and defeats its purpose. `KeyArt.test.tsx` holds the exact
// output for a few IDs; if that test fails, undo the change rather than the test.

import type { ReactNode } from "react";

function keyBytes(id: string) {
  const bytes: number[] = [];
  for (let i = 0; i + 1 < id.length; i += 2) bytes.push(parseInt(id.slice(i, i + 2), 16) || 0);
  while (bytes.length < 32) bytes.push(0);
  return bytes;
}

/// A picture drawn from a public key: 64 bits of it decide the pattern, more decide the
/// colours. Two different keys give visibly different pictures, so a second person using
/// someone's name cannot also have their picture.
export function KeyArt({ id, size = 96 }: { id: string; size?: number }) {
  const b = keyBytes(id);
  const hue = ((b[8] << 8) | b[9]) % 360;
  const inks = [
    `hsl(${hue} 72% 60%)`,
    `hsl(${(hue + 80 + (b[10] % 80)) % 360} 62% 50%)`,
    `hsl(${(hue + 190 + (b[11] % 90)) % 360} 78% 72%)`,
  ];
  const cells: ReactNode[] = [];
  for (let row = 0; row < 8; row++) {
    for (let col = 0; col < 4; col++) {
      const v = (b[row] >> (col * 2)) & 3;
      if (!v) continue;
      // Mirrored left to right, which is what makes it read as a figure.
      for (const x of [col, 7 - col]) {
        cells.push(<rect key={`${row}-${x}`} x={x + 1} y={row + 1} width="1.03" height="1.03" fill={inks[v - 1]} />);
      }
    }
  }
  return (
    <svg className="key-art" width={size} height={size} viewBox="0 0 10 10" role="img" aria-label="Key picture">
      <rect width="10" height="10" rx="1.6" fill={`hsl(${hue} 28% 13%)`} />
      {cells}
    </svg>
  );
}

export const fingerprint = (id: string) =>
  `${id.slice(0, 4)} ${id.slice(4, 8)} ${id.slice(8, 12)} … ${id.slice(-8, -4)} ${id.slice(-4)}`;
