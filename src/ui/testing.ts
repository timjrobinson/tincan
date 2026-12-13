// What the tests that render need of a page: somewhere to put a component, and a person's
// hands. jsdom lays nothing out and lacks a few things the components ask the window for;
// `mount` says the least that makes them carry on.

import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/// Lets promises that are ready run, and React draw what they changed.
export const settled = () =>
  act(async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
  });

/// Draws `node` in the page. Returns what takes it away again.
export function mount(node: ReactNode) {
  Element.prototype.getClientRects = () => [{}] as unknown as DOMRectList;
  Element.prototype.scrollIntoView = () => {};
  window.matchMedia ??= ((query: string) => ({
    matches: false,
    media: query,
    addEventListener() {},
    removeEventListener() {},
  })) as unknown as typeof window.matchMedia;
  URL.createObjectURL ??= () => `blob:${Math.random()}`;
  URL.revokeObjectURL ??= () => {};
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  act(() => root.render(node));
  return () => {
    act(() => root.unmount());
    host.remove();
  };
}

export const $ = <T extends HTMLElement = HTMLElement>(selector: string) => document.querySelector<T>(selector)!;
/// The button, link or field a person would find by this name.
export const named = <T extends HTMLElement = HTMLElement>(label: string) =>
  $<T>(`[aria-label="${label}"]`) ??
  (Array.from(document.querySelectorAll<T>("button, a")).find((el) => el.textContent?.trim() === label) as T);

export const click = (el: Element) => act(async () => (el as HTMLElement).click());

export const press = (key: string, more: KeyboardEventInit = {}) =>
  act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(
      new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...more }),
    );
  });

/// Puts text in a field the way typing or pasting does, so React hears of it.
export const type = (field: HTMLInputElement | HTMLTextAreaElement, text: string) =>
  act(async () => {
    const proto = field instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, "value")!.set!.call(field, text);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
