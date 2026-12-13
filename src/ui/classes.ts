// Class names. Each folder's stylesheet is a CSS module (`<folder>.module.css`): the names
// in it are rewritten when the app is built, so a rule in one folder cannot reach an
// element of another by sharing a name with it.
//
// An element is given its classes by plain name, through its folder's `c()`:
// `className={c("msg head")}`. `c` adds, for each name, what that name is called in the
// folder's own module and in the shared one here. The plain name stays on the element as
// well. It carries no style of its own, except for the few classes that are shared on
// purpose (the buttons and other controls in `styles/base.css`); it is what tests and
// scripts find elements by, and what another folder's stylesheet names, as
// `:global(.name)`, when it has to say something about an element that is not its own.

import styles from "./ui.module.css";

type Names = Readonly<Record<string, string>>;

/// Makes the `c()` of a folder, from the modules whose rules its elements may use.
export function scoped(...modules: Names[]) {
  const known = new Map<string, string | undefined>();
  return (names: string | false | null | undefined): string | undefined => {
    if (!names) return undefined;
    if (!known.has(names)) {
      const out: string[] = [];
      for (const name of names.split(/\s+/)) {
        if (!name) continue;
        out.push(name);
        for (const module of modules) {
          // A name already rewritten (handed on from another folder) is not in any module.
          if (Object.hasOwn(module, name) && module[name] !== name) out.push(module[name]);
        }
      }
      known.set(names, out.join(" ") || undefined);
    }
    return known.get(names);
  };
}

/// The shared pieces' own.
export const ui: Names = styles;
export const c = scoped(ui);
