// Sample automations for the diagram's tests: the shapes the definition
// format allows (branches, loops with visit limits, person gates, several
// entry points, a values table), written as the backend's canonical bytes
// would hold them (keys sorted, no whitespace).

import { stableJson } from "./definition";

/** A work item becomes a pull request: a review loop and a fix loop. */
export const ITEM_TO_PR = {
  id: "item-to-pr",
  label: "Work item to pull request",
  entry: [{ on: "work-item", at: "intake" }],
  steps: {
    intake: {
      kind: "script",
      run: "builtin:classify",
      next: [
        { when: { labels: { has: "needs-design" } }, goto: "needs-you", ask: "Needs design before planning" },
        { otherwise: "project" },
      ],
    },
    project: { kind: "script", run: "builtin:ensure-project-and-worktree", next: [{ otherwise: "plan" }] },
    plan: {
      kind: "agent",
      role: "planner",
      values: [{ when: { repo: "frontend" }, set: { skill: "/frontend-planner" } }, { otherwise: { skill: "/planner" } }],
      produces: "plan",
      next: [{ otherwise: "build" }],
    },
    build: {
      kind: "agent",
      role: "worker",
      executor: { prefer: "delegate:remote", fallback: "local" },
      produces: "branch",
      next: [{ otherwise: "review" }],
    },
    review: {
      kind: "agent",
      role: "reviewer",
      fresh: true,
      differs_from: "build",
      produces: "findings",
      next: [
        { when: { "findings.blocking": { gt: 0 }, visits: { lt: 3 } }, goto: "fix" },
        { when: { "findings.blocking": { gt: 0 } }, goto: "needs-you", ask: "Still blocking after 3 rounds" },
        { otherwise: "validate" },
      ],
    },
    fix: { kind: "agent", role: "worker", next: [{ otherwise: "review" }] },
    validate: {
      kind: "script",
      run: "env:check",
      next: [{ when: { result: "fail", visits: { lt: 3 } }, goto: "fix" }, { otherwise: "publish" }],
    },
    publish: {
      kind: "script",
      run: "builtin:publish-pr",
      values: [{ otherwise: { mode: "draft" } }],
      gate: "person",
      next: [{ otherwise: "done" }],
    },
  },
};

/** Review pull requests that ask for me. */
export const REVIEW_QUEUE = {
  id: "review-queue",
  entry: [{ on: "pr", when: { "pr.role": "reviewing" }, at: "review" }],
  steps: {
    review: {
      kind: "agent",
      role: "reviewer",
      values: [
        { when: { "origin.delegated": true }, set: { address_to: "delegate-user" } },
        { when: { repo: "frontend" }, set: { skill: "/frontend-reviewer" } },
        { otherwise: { skill: "/reviewer" } },
      ],
      produces: "findings",
      next: [{ otherwise: "post" }],
    },
    post: { kind: "script", run: "builtin:post-review", gate: "person", next: [{ otherwise: "done" }] },
  },
};

/** Feedback on my own pull request: triage, fix, recheck, push, reply. */
export const MY_PR_FEEDBACK = {
  id: "my-pr-feedback",
  batching: "review-round",
  entry: [
    { on: "pr-feedback", when: { "pr.role": "mine" }, at: "triage" },
    { on: "manual", at: "fix" },
  ],
  steps: {
    triage: {
      kind: "agent",
      role: "triager",
      produces: "verdicts",
      next: [{ when: { "verdicts.valid": { gt: 0 } }, goto: "fix" }, { otherwise: "reply" }],
    },
    fix: { kind: "agent", role: "worker", next: [{ otherwise: "recheck" }] },
    recheck: {
      kind: "agent",
      role: "reviewer",
      fresh: true,
      differs_from: "fix",
      next: [
        { when: { "findings.blocking": { gt: 0 }, visits: { lt: 3 } }, goto: "fix" },
        { when: { "findings.blocking": { gt: 0 } }, goto: "needs-you" },
        { otherwise: "push" },
      ],
    },
    push: { kind: "script", run: "builtin:push-branch", gate: "person-key", next: [{ otherwise: "reply" }] },
    reply: { kind: "script", run: "builtin:draft-replies", gate: "person", next: [{ otherwise: "done" }] },
  },
};

/** A wide fan-out with a self-loop, a park and a very long step name. */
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
