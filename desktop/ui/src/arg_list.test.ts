// @vitest-environment jsdom
//
// The argument list: rows and text always say the same, order and content
// are kept exactly, and it can be worked from the keyboard.
import { afterEach, describe, expect, it } from "vitest";
import { ArgList, argLines, readsAsValue } from "./arg_list";

function mount(value: string[] = []): ArgList {
  const list = new ArgList({
    field: "args",
    label: "Args",
    value,
    example: "--verbose",
    clean: (l) => (l.trim() === "" ? "" : l),
  });
  document.body.appendChild(list.element);
  return list;
}

const inputs = (l: ArgList): HTMLTextAreaElement[] => [...l.element.querySelectorAll<HTMLTextAreaElement>(".chappa-args-row textarea")];
const buttons = (l: ArgList, action: string): HTMLButtonElement[] => [
  ...l.element.querySelectorAll<HTMLButtonElement>(`[data-action=${action}]`),
];
const text = (l: ArgList): HTMLTextAreaElement => l.element.querySelector<HTMLTextAreaElement>("[data-field=args]")!;
const note = (l: ArgList): string => l.element.querySelector(".chappa-args-note")!.textContent!;
const mode = (l: ArgList): HTMLButtonElement => buttons(l, "argsMode")[0];

function type(input: HTMLTextAreaElement, value: string): void {
  input.value = value;
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function key(el: HTMLElement, name: string, init: KeyboardEventInit = {}): KeyboardEvent {
  const e = new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, ...init });
  el.dispatchEvent(e);
  return e;
}

function paste(el: HTMLElement, data: string): Event {
  const e = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(e, "clipboardData", { value: { getData: () => data } });
  el.dispatchEvent(e);
  return e;
}

afterEach(() => document.body.replaceChildren());

describe("the argument list", () => {
  it("shows a row per argument, and an untouched list gives back exactly what it was given", () => {
    const stored = ["--settings", "/a path/with spaces.json", "--x=1", "-m", "big", " padded "];
    const list = mount(stored);
    expect(inputs(list).map((i) => i.value)).toEqual(stored);
    expect(list.value()).toEqual(stored);
    expect(text(list).hidden).toBe(true);
    expect(text(list).value).toBe(stored.join("\n"));
  });

  it("adds, edits and removes; blank rows are not arguments", () => {
    const list = mount(["a"]);
    buttons(list, "addArg")[0].click();
    expect(document.activeElement).toBe(inputs(list)[1]);
    expect(list.value()).toEqual(["a"]);
    type(inputs(list)[1], "b c");
    expect(list.value()).toEqual(["a", "b c"]);
    expect(text(list).value).toBe("a\nb c");
    buttons(list, "removeArg")[0].click();
    expect(list.value()).toEqual(["b c"]);
  });

  it("after a removal the focus is on the row that took its place, the one before, or Add", () => {
    const list = mount(["a", "b", "c"]);
    buttons(list, "removeArg")[1].click();
    expect((document.activeElement as HTMLTextAreaElement).value).toBe("c");
    buttons(list, "removeArg")[1].click();
    expect((document.activeElement as HTMLTextAreaElement).value).toBe("a");
    buttons(list, "removeArg")[0].click();
    expect(document.activeElement).toBe(buttons(list, "addArg")[0]);
    expect(list.value()).toEqual([]);
  });

  it("reorders with the buttons, the focus staying with the moved row", () => {
    const list = mount(["a", "b", "c"]);
    expect(buttons(list, "argUp")[0].disabled).toBe(true);
    expect(buttons(list, "argDown")[2].disabled).toBe(true);
    buttons(list, "argUp")[2].click();
    expect(list.value()).toEqual(["a", "c", "b"]);
    expect(document.activeElement).toBe(buttons(list, "argUp")[1]);
    buttons(list, "argUp")[1].click();
    expect(list.value()).toEqual(["c", "a", "b"]);
    // It cannot go further up: its other arrow takes the focus.
    expect(document.activeElement).toBe(buttons(list, "argDown")[0]);
  });

  it("from the keyboard: Enter goes on to a new row, Alt+arrows move one", () => {
    const list = mount(["a", "b"]);
    inputs(list)[0].focus();
    expect(key(inputs(list)[0], "Enter").defaultPrevented).toBe(true);
    expect(inputs(list).map((i) => i.value)).toEqual(["a", "", "b"]);
    expect(document.activeElement).toBe(inputs(list)[1]);
    // An empty row does not add another, and Enter that ends a composition
    // is the input method's.
    key(inputs(list)[1], "Enter");
    key(inputs(list)[0], "Enter", { isComposing: true });
    expect(inputs(list)).toHaveLength(3);
    expect(key(inputs(list)[0], "Enter", { shiftKey: true }).defaultPrevented).toBe(false);
    type(inputs(list)[1], "x");
    key(inputs(list)[1], "ArrowDown", { altKey: true });
    expect(list.value()).toEqual(["a", "b", "x"]);
    expect((document.activeElement as HTMLTextAreaElement).value).toBe("x");
    key(inputs(list)[2], "ArrowDown", { altKey: true });
    expect(list.value()).toEqual(["a", "b", "x"]);
    for (const b of list.element.querySelectorAll("button")) expect(b.tabIndex).toBe(0);
    expect(buttons(list, "removeArg")[1].getAttribute("aria-label")).toBe("Remove argument 2");
  });

  it("pasting several lines makes a row of each, in place of an empty or selected row and after any other", () => {
    const list = mount(["a", "z"]);
    inputs(list)[0].setSelectionRange(1, 1);
    expect(paste(inputs(list)[0], "--one\r\n\r\ntwo words\n").defaultPrevented).toBe(true);
    expect(list.value()).toEqual(["a", "--one", "two words", "z"]);
    expect((document.activeElement as HTMLTextAreaElement).value).toBe("two words");
    inputs(list)[0].setSelectionRange(0, 1);
    paste(inputs(list)[0], "b\nc");
    expect(list.value()).toEqual(["b", "c", "--one", "two words", "z"]);
    // One line, with or without its line end, is ordinary text.
    expect(paste(inputs(list)[0], "plain").defaultPrevented).toBe(false);
    inputs(list)[0].setSelectionRange(1, 1);
    paste(inputs(list)[0], "ob\n");
    expect(list.value()[0]).toBe("bob");
  });

  it("list, text and list again: the same arguments, and the view that was edited counts", () => {
    const list = mount(["-m", "big model", "x"]);
    type(inputs(list)[2], "y");
    mode(list).click();
    expect(text(list).hidden).toBe(false);
    expect(document.activeElement).toBe(text(list));
    expect(text(list).value).toBe("-m\nbig model\ny");
    expect(list.value()).toEqual(["-m", "big model", "y"]);
    text(list).value = "one\n\n  \ntwo";
    expect(list.value()).toEqual(["one", "two"]);
    mode(list).click();
    expect(text(list).hidden).toBe(true);
    expect(inputs(list).map((i) => i.value)).toEqual(["one", "two"]);
    expect(text(list).value).toBe("one\ntwo");
    expect(list.value()).toEqual(["one", "two"]);
  });

  it("an argument with line breaks is kept exactly and is not flattened to text", () => {
    const stored = ["--prompt", "first\r\nsecond\nthird", "end"];
    const list = mount(stored);
    expect(list.value()).toEqual(stored);
    type(inputs(list)[2], "END");
    expect(list.value()).toEqual(["--prompt", "first\r\nsecond\nthird", "END"]);
    mode(list).click();
    expect(text(list).hidden).toBe(true);
    expect(note(list)).toContain("Argument 2 contains a line break");
    expect(list.value()[1]).toBe(stored[1]);
    // An edit inside it keeps it one argument.
    type(inputs(list)[1], "first\nsecond");
    expect(note(list)).toBe("");
    expect(list.value()).toEqual(["--prompt", "first\nsecond", "END"]);
    buttons(list, "removeArg")[1].click();
    mode(list).click();
    expect(text(list).value).toBe("--prompt\nEND");
  });

  it("a stored empty argument is kept too", () => {
    const list = mount(["--name", "", "x"]);
    expect(list.value()).toEqual(["--name", "", "x"]);
    mode(list).click();
    expect(note(list)).toContain("Argument 2 is empty");
    expect(list.value()).toEqual(["--name", "", "x"]);
  });

  it("a value is only drawn as belonging to the option before it", () => {
    const list = mount(["--settings", "/a/b.json", "-m", "--x=1", "loose", "last"]);
    expect(inputs(list).map((i) => i.closest(".chappa-args-row")!.classList.contains("chappa-args-value"))).toEqual([
      false, true, false, false, false, false,
    ]);
    expect(readsAsValue(undefined, "a")).toBe(false);
    expect(readsAsValue("--", "a")).toBe(false);
    expect(list.value()).toHaveLength(6);
  });

  it("switched off, nothing in it can be used", () => {
    const list = mount(["a", "b"]);
    list.setDisabled(true);
    const controls = [...list.element.querySelectorAll<HTMLButtonElement | HTMLTextAreaElement>("button,textarea")];
    expect(controls.every((c) => c.disabled)).toBe(true);
    list.setDisabled(false);
    expect(inputs(list)[0].disabled).toBe(false);
    expect(list.value()).toEqual(["a", "b"]);
  });

  it("reads lines of any system, blank ones dropped", () => {
    expect(argLines("a\r\nb\rc\n\n d ", (l) => l)).toEqual(["a", "b", "c", " d "]);
  });
});
