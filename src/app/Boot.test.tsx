// @vitest-environment jsdom
// What comes before the app: the question whether it is locked, the password, and what
// is shown when either goes wrong. The core is a stand-in answered by hand.

import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { snapshot } from "../state/testing";
import { $, click, mount, named, settled, type } from "../ui/testing";

const core = vi.hoisted(() => ({
  answers: {} as Record<string, (args: Record<string, unknown>) => unknown>,
  calls: [] as { cmd: string; args: Record<string, unknown> }[],
}));

vi.mock("../api/core", async (original) => {
  const real = await original<typeof import("../api/core")>();
  return {
    ...real,
    subscribe: async () => () => {},
    invoke: async (cmd: string, args: Record<string, unknown> = {}) => {
      core.calls.push({ cmd, args });
      try {
        return (await core.answers[cmd]?.(args)) ?? null;
      } catch (err) {
        throw real.toApiError(err);
      }
    },
  };
});

const reload = vi.fn();
let unmount = () => {};

/// Starts the page as a (re)load does: nothing remembered from before.
async function load() {
  unmount();
  vi.resetModules();
  const { Boot } = await import("./Boot");
  unmount = mount(<Boot />);
  await settled();
}

const asked = (cmd: string) => core.calls.filter((c) => c.cmd === cmd);
const heading = () => $("h1")?.textContent;
const alert = () => $('[role="alert"]')?.textContent;

beforeEach(() => {
  core.answers = {};
  core.calls = [];
  reload.mockClear();
  vi.stubGlobal("location", { reload });
});
afterEach(() => {
  unmount();
  unmount = () => {};
  vi.unstubAllGlobals();
});

test("locked, then the password, then the app", async () => {
  let open = false;
  core.answers.locked = () => !open;
  core.answers.unlock = ({ password }) => {
    if (password !== "sesame") throw { code: "bad_password", message: "wrong password" };
    open = true;
    return null;
  };
  core.answers.get_state = () => ({ ...snapshot([]), me: { id: "me", device: "dev", name: null, devices: 1 } });

  await load();
  expect(heading()).toBe("Tincan is locked");
  // Nothing of the core is asked for while it is locked.
  expect(asked("get_state")).toEqual([]);
  const unlock = named<HTMLButtonElement>("Unlock");
  expect(unlock.disabled).toBe(true);

  await type(named<HTMLInputElement>("Password"), "sesame");
  expect(unlock.disabled).toBe(false);
  await click(unlock);
  await settled();
  expect(asked("unlock").map((c) => c.args)).toEqual([{ password: "sesame" }]);
  expect(alert()).toBeUndefined();
  // The page starts again from the top, and stays busy until it has.
  expect(reload).toHaveBeenCalledTimes(1);
  expect(unlock.disabled).toBe(true);
  expect(unlock.textContent).toBe("Unlocking…");

  await load();
  expect(asked("get_state").length).toBe(1);
  expect(heading()).toBe("Welcome to Tincan");
});

test("a wrong password is told by its code, not by the words that came with it", async () => {
  core.answers.locked = () => true;
  core.answers.unlock = () => {
    throw { code: "bad_password", message: "vault: aead failure" };
  };
  await load();
  await type(named<HTMLInputElement>("Password"), "guess");
  await click(named("Unlock"));
  await settled();
  expect(alert()).toBe("That is not the password.");
  expect(reload).not.toHaveBeenCalled();
  expect(heading()).toBe("Tincan is locked");
  // They can try again.
  expect(named<HTMLButtonElement>("Unlock").disabled).toBe(false);

  // Anything else is said as it came, even if its words speak of a password.
  core.answers.unlock = () => {
    throw { code: "in_use", message: "another copy has the wrong password open" };
  };
  await click(named("Unlock"));
  await settled();
  expect(alert()).toBe("another copy has the wrong password open");
  expect(reload).not.toHaveBeenCalled();
});

test("when the question itself fails that is said, with a way to ask again", async () => {
  let down = true;
  core.answers.locked = () => {
    if (down) throw new Error("connection refused");
    return false;
  };
  core.answers.get_state = () => ({ ...snapshot([]), me: { id: "me", device: "dev", name: null, devices: 1 } });
  await load();
  expect(heading()).toBe("Tincan is not answering");
  expect(document.body.textContent).toContain("connection refused");
  // Not taken for "not locked": the app was not started.
  expect(asked("get_state")).toEqual([]);

  await click(named("Try again"));
  await settled();
  expect(heading()).toBe("Tincan is not answering");
  expect(asked("locked").length).toBe(2);

  down = false;
  await click(named("Try again"));
  await settled();
  expect(asked("locked").length).toBe(3);
  expect(asked("get_state").length).toBe(1);
  expect(heading()).toBe("Welcome to Tincan");
});
