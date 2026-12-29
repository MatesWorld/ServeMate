import { expect, test } from "bun:test";
import { Window } from "happy-dom";
import { act } from "react";
import { useExitAnimation } from "../src/hooks/useExitAnimation";
import { useTextDraft } from "../src/hooks/useTextDraft";

const window = new Window();
Object.assign(globalThis, {
  window,
  document: window.document,
  IS_REACT_ACT_ENVIRONMENT: true,
  matchMedia: window.matchMedia.bind(window),
  getComputedStyle: window.getComputedStyle.bind(window),
  HTMLInputElement: window.HTMLInputElement,
  HTMLTextAreaElement: window.HTMLTextAreaElement,
  HTMLSelectElement: window.HTMLSelectElement,
  HTMLCanvasElement: window.HTMLCanvasElement,
});
const { createRoot } = await import("react-dom/client");

test("closing a visible file picker leaves an inert copy without assigning its file", async () => {
  function Dialog() {
    return (
      <div ref={useExitAnimation()} style={{ opacity: 1 }}>
        <input type="file" hidden />
        <input type="text" />
      </div>
    );
  }
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  await act(() => root.render(<Dialog />));
  const [picker, text] = host.querySelectorAll("input");
  const files = new window.DataTransfer();
  files.items.add(new window.File(["model"], "local.gguf"));
  picker.files = files.files;
  expect(picker.value).toContain("local.gguf");
  text.value = "kept";
  await act(() => root.render(null));
  const copy = host.querySelector<HTMLElement>("[data-leaving]")!;
  expect(copy.inert).toBe(true);
  expect(copy.querySelector<HTMLInputElement>('input[type="text"]')!.value).toBe("kept");
  await act(() => root.unmount());
  host.remove();
});

test("delayed saves and remote changes leave newer typing alone", async () => {
  const writes: string[] = [];
  let finish: (success: boolean) => void;
  function Field({ saved }: { saved: string }) {
    const field = useTextDraft(saved, (value) => {
      writes.push(value);
      return new Promise((resolve) => { finish = resolve; });
    });
    return <input {...field} />;
  }
  const root = createRoot(document.body);
  const show = (saved: string) => act(() => root.render(<Field saved={saved} />));
  await show("old");
  const input = document.querySelector("input")!;
  const type = (value: string) => act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  const key = (key: string) => act(() => {
    input.dispatchEvent(new window.KeyboardEvent("keydown", { key, bubbles: true }));
  });
  await type("first");
  await key("Enter");
  await type("second");
  await show("first");
  await show("remote");
  expect(input.value).toBe("second");
  await key("Enter");
  await act(() => { input.dispatchEvent(new window.FocusEvent("focusout", { bubbles: true })); });
  expect(writes).toEqual(["first"]);
  await act(async () => finish(true));
  expect(writes).toEqual(["first", "second"]);
  expect(input.value).toBe("second");
  await act(async () => finish(false));
  expect(input.value).toBe("second");
  await key("Escape");
  expect(input.value).toBe("remote");
  await type("third");
  await key("Enter");
  await show("third");
  await act(async () => finish(true));
  await show("later");
  expect(input.value).toBe("later");
  await act(() => root.unmount());
});
