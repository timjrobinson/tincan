// The shape of src/, held by a test so it stays that way:
// - no file imports, directly or through others, something that imports it back;
// - `api` imports nothing of the app; `state` only `api`; `ui` only those two;
// - the features (chat, sidebar, members, stream, dialogs) do not import `app`, which is
//   what puts them together.

import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, normalize, relative } from "node:path";
import { expect, test } from "vitest";

const root = dirname(new URL(import.meta.url).pathname);

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return files(path);
    return /\.tsx?$/.test(name) ? [path] : [];
  });
}

function resolve(from: string, spec: string): string | null {
  const base = normalize(join(dirname(from), spec));
  for (const path of [`${base}.ts`, `${base}.tsx`, join(base, "index.ts")]) {
    try {
      if (statSync(path).isFile()) return path;
    } catch {
      // Not that one.
    }
  }
  return null;
}

const graph = new Map<string, string[]>();
for (const file of files(root)) {
  const imports = [...readFileSync(file, "utf8").matchAll(/from "(\.[^"]+)"/g)]
    .map((m) => resolve(file, m[1]))
    .filter((p): p is string => p !== null);
  graph.set(file, imports);
}
const short = (path: string) => relative(root, path);
const folder = (path: string) => (short(path).includes("/") ? short(path).split("/")[0] : ".");

test("no import cycles", () => {
  const done = new Set<string>();
  const cycles: string[] = [];
  const walk = (file: string, trail: string[]) => {
    if (trail.includes(file)) {
      cycles.push([...trail.slice(trail.indexOf(file)), file].map(short).join(" -> "));
      return;
    }
    if (done.has(file)) return;
    for (const next of graph.get(file) ?? []) walk(next, [...trail, file]);
    done.add(file);
  };
  for (const file of graph.keys()) walk(file, []);
  expect(cycles).toEqual([]);
});

test("layers only import downwards", () => {
  const allowed: Record<string, string[]> = {
    api: [],
    state: ["api", "."],
    ui: ["api", "state", "."],
    stream: ["api", "state", "ui", "."],
    chat: ["api", "state", "ui", "stream", "."],
    sidebar: ["api", "state", "ui", "."],
    members: ["api", "state", "ui", "."],
    dialogs: ["api", "state", "ui", "."],
    app: ["api", "state", "ui", "chat", "sidebar", "members", "dialogs", "."],
  };
  const wrong: string[] = [];
  for (const [file, imports] of graph) {
    const from = folder(file);
    if (from === "." || file.includes(".test.")) continue;
    for (const to of imports) {
      // Only limits.ts may be imported from the top level.
      if (folder(to) === "." && short(to) !== "limits.ts") wrong.push(`${short(file)} -> ${short(to)}`);
      else if (folder(to) !== from && !allowed[from]?.includes(folder(to))) {
        wrong.push(`${short(file)} -> ${short(to)}`);
      }
    }
  }
  expect(wrong).toEqual([]);
});
