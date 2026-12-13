// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test } from "vitest";
import { Modal } from "./Modal";
import { Picker } from "./Picker";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLElement;
let root: Root;
beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  // jsdom lays nothing out; say that everything is on show.
  Element.prototype.getClientRects = () => [{}] as unknown as DOMRectList;
  Element.prototype.scrollIntoView = () => {};
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

const press = (key: string, more: KeyboardEventInit = {}) =>
  act(() => {
    (document.activeElement ?? document.body).dispatchEvent(
      new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...more }),
    );
  });
const click = (el: Element) => act(() => (el as HTMLElement).click());
const $ = (selector: string) => document.querySelector<HTMLElement>(selector)!;

function Page() {
  const [open, setOpen] = useState(false);
  const [tick, setTick] = useState(0);
  const [size, setSize] = useState(1);
  return (
    <>
      <button id="opener" onClick={() => setOpen(true)}>
        Open
      </button>
      <button id="tick" onClick={() => setTick(tick + 1)}>
        {tick}
      </button>
      {open && (
        // A new function every render, as callers used to pass.
        <Modal title="Test" onClose={() => setOpen(false)}>
          <input id="first" />
          <Picker
            label="Size"
            value={size}
            options={[
              [1, "One"],
              [2, "Two"],
              [3, "Three"],
            ]}
            onChange={setSize}
          />
          <button id="last">Last</button>
        </Modal>
      )}
    </>
  );
}

test("a dialog takes focus once, keeps Tab inside, and gives focus back", () => {
  act(() => root.render(<Page />));
  $("#opener").focus();
  click($("#opener"));
  expect(document.activeElement).toBe($("#first"));

  // The page re-renders behind it (a message arrived): focus stays where the person put it.
  $("#last").focus();
  click($("#tick"));
  $("#last").focus();
  act(() => root.render(<Page />));
  expect(document.activeElement).toBe($("#last"));

  // Tab from the last thing goes to the first, and back.
  press("Tab");
  expect(document.activeElement).toBe($('[aria-label="Close"]'));
  press("Tab", { shiftKey: true });
  expect(document.activeElement).toBe($("#last"));

  press("Escape");
  expect($(".modal")).toBeNull();
  expect(document.activeElement).toBe($("#opener"));
});

test("a list inside a dialog works from the keyboard, and its Escape is its own", () => {
  act(() => root.render(<Page />));
  click($("#opener"));
  const button = $(".picker-button");
  click(button);
  const options = () => Array.from(document.querySelectorAll<HTMLElement>('[role="option"]'));
  // Opens on the chosen one.
  expect(document.activeElement).toBe(options()[0]);
  press("ArrowDown");
  expect(document.activeElement).toBe(options()[1]);
  press("ArrowUp");
  press("ArrowUp");
  expect(document.activeElement).toBe(options()[2]);
  press("Home");
  expect(document.activeElement).toBe(options()[0]);

  // Escape closes the list, not the dialog, and focus returns to the button.
  press("Escape");
  expect(options()).toEqual([]);
  expect($(".modal")).not.toBeNull();
  expect(document.activeElement).toBe(button);

  click(button);
  press("End");
  click(document.activeElement!);
  expect(button.textContent).toBe("Three");
  expect(document.activeElement).toBe(button);
});
