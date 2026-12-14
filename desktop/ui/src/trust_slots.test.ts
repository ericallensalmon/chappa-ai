import { describe, expect, it } from "vitest";
import { TrustSlots, isStaleTrust, type TrustShow } from "./trust_slots";

/** A prompt the test answers by hand; it ignores its signal, like a dialog
 *  that is slow to close. */
function manual() {
  const shown: Array<{ content: string; slot: TrustShow; answer: (v: boolean) => void }> = [];
  const show = (content: string) => (slot: TrustShow) =>
    new Promise<boolean>((resolve) => shown.push({ content, slot, answer: resolve }));
  return { shown, show };
}

describe("TrustSlots", () => {
  it("a newer prompt for the same target replaces the open one, which answers superseded", async () => {
    const slots = new TrustSlots();
    const m = manual();
    const first = slots.ask("p1", "h1", m.show("h1"));
    const second = slots.ask("p1", "h2", m.show("h2"));
    expect(await first).toBe("superseded");
    expect(m.shown[0].slot.signal.aborted).toBe(true);
    expect(m.shown[1].slot.changedAgain).toBe(true);
    expect(slots.openContent("p1")).toBe("h2");
    m.shown[1].answer(true);
    expect(await second).toBe(true);
    expect(slots.openContent("p1")).toBeNull();
  });

  it("a superseded prompt's late Run is never its answer", async () => {
    const slots = new TrustSlots();
    const m = manual();
    const first = slots.ask("p1", "h1", m.show("h1"));
    void slots.ask("p1", "h2", m.show("h2"));
    m.shown[0].answer(true);
    expect(await first).toBe("superseded");
  });

  it("the prompt for content already on screen does not open twice", async () => {
    const slots = new TrustSlots();
    const m = manual();
    const first = slots.ask("p1", "h1", m.show("h1"));
    expect(await slots.ask("p1", "h1", m.show("h1"))).toBeNull();
    expect(m.shown.length).toBe(1);
    expect(m.shown[0].slot.changedAgain).toBe(false);
    m.shown[0].answer(false);
    expect(await first).toBe(false);
  });

  it("targets are independent", async () => {
    const slots = new TrustSlots();
    const m = manual();
    const a = slots.ask("p1", "h1", m.show("h1"));
    const b = slots.ask("p2", "h1", m.show("h1"));
    m.shown[0].answer(true);
    m.shown[1].answer(false);
    expect(await a).toBe(true);
    expect(await b).toBe(false);
  });

  it("settling on other content closes the open prompt; newer content counts as newer", async () => {
    const slots = new TrustSlots();
    const m = manual();
    const first = slots.ask("p1", "h1", m.show("h1"));
    expect(slots.hasNewer("p1", "h1")).toBe(false);
    slots.settle("p1", "trusted");
    expect(await first).toBe("superseded");
    expect(slots.hasNewer("p1", "h1")).toBe(true);
  });

  it("recognises the backend's changed-after-the-prompt refusals", () => {
    expect(isStaleTrust(new Error("chappa.yml changed after the prompt was shown; nothing was trusted"))).toBe(true);
    expect(isStaleTrust("the workspace file changed after the prompt was shown; nothing was trusted")).toBe(true);
    expect(isStaleTrust(new Error("project 3 is not open"))).toBe(false);
  });
});
