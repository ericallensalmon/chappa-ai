// Sample automations for the diagram's tests. Three are the automation
// crate's own samples, as the canonical bytes it writes (`fixtures/`); one
// more, written here, adds a wide fan-out, a self-loop, Park and a long step
// name.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { stableJson } from "./definition";

/** The exact bytes of a fixture: the canonical bytes the automation crate
 *  writes for its sample definitions (a test there keeps them equal). */
export function fixtureBytes(name: FixtureName): Uint8Array {
  // vitest runs from the UI package's folder.
  return new Uint8Array(readFileSync(join(process.cwd(), "src", "automation", "fixtures", `${name}.json`)));
}

export type FixtureName = "item-to-pr" | "review-queue" | "my-pr-feedback";

// The fixtures parsed, for tests that change one part and draw the result.
// The types are what the tests reach into; the files are the source.
const fixture = (name: FixtureName): any => JSON.parse(new TextDecoder().decode(fixtureBytes(name)));

/** A work item becomes a pull request: a review loop and a fix loop. */
export const ITEM_TO_PR = fixture("item-to-pr");

/** Review pull requests that ask for me. */
export const REVIEW_QUEUE = fixture("review-queue");

/** Feedback on my own pull request: triage, fix, recheck, push, reply. */
export const MY_PR_FEEDBACK = fixture("my-pr-feedback");

/** A wide fan-out with a self-loop, a park and a very long step name (in the
 *  shorthand a person writes; the reader takes both forms). */
export const FAN_OUT = {
  id: "fan-out",
  entry: [{ on: "work-item", at: "sort" }],
  steps: {
    sort: {
      kind: "script",
      run: "builtin:classify",
      next: [
        { when: { "item.type": "bug" }, goto: "a-very-long-step-name-that-cannot-possibly-fit-inside-one-node" },
        { when: { "item.type": "feature" }, goto: "plan" },
        { when: { "item.age_days": { gt: 90 } }, goto: "park" },
        { when: { "item.labels": { has: "question" } }, goto: "needs-you", ask: "Is this still wanted?" },
        { otherwise: "wait" },
      ],
    },
    "a-very-long-step-name-that-cannot-possibly-fit-inside-one-node": {
      kind: "agent",
      role: "worker",
      next: [{ otherwise: "done" }],
    },
    plan: { kind: "agent", role: "planner", next: [{ otherwise: "done" }] },
    wait: {
      kind: "wait",
      run: "ci",
      next: [{ when: { result: "pending", visits: { lt: 10 } }, goto: "wait" }, { otherwise: "done" }],
    },
  },
};

export const SAMPLES = { ITEM_TO_PR, REVIEW_QUEUE, MY_PR_FEEDBACK, FAN_OUT };

/** A sample's canonical bytes. */
export function bytesOf(def: unknown): Uint8Array {
  return new TextEncoder().encode(stableJson(def));
}

/** A deep copy to change in a test. */
export function clone<T>(v: T): T {
  return JSON.parse(JSON.stringify(v)) as T;
}
