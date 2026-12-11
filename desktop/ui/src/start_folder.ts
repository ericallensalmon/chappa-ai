// Where an agent starts when it has no project, and the warning before an
// agent starts in the home folder or at a root.
//
// A workspace agent belongs to no project, so its folder is chosen at
// launch: the folder last chosen for that agent tool is offered, and with
// none chosen yet the agent starts in the app's own scratch folder for
// agents (Rust creates it, owner-only). Rust refuses any agent whose folder
// would be the home folder or a root unless the person confirmed exactly
// that here; the refusal starts with EXPOSED_LEAD and this module turns it
// into Choose folder / Start anyway / Cancel.

import { choiceDialog } from "./dialog";

/** The lead of Rust's refusal for an agent about to start in the home
 *  folder or at a root (`start_folder::EXPOSED_LEAD`). */
export const EXPOSED_LEAD = "refused: this agent would start in ";

/** What Rust's refusal says after its lead and before the reason: "your
 *  home folder (<path>)" or "the root of <path>". */
const EXPOSED_TAIL = " and could reach everything in it";

/** Where the folder last chosen for each agent tool is kept. localStorage:
 *  a convenience for the next launch, not a setting; losing it only means
 *  the scratch folder is offered again. */
const FOLDER_KEY_PREFIX = "chappa-ai.agentStartFolder.";

/** localStorage, or null where there is none or touching it throws. */
function safeStorage(): Storage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

/** The folder last chosen for tool `toolId`, or null. */
export function rememberedFolder(toolId: number, storage: Storage | null = safeStorage()): string | null {
  try {
    const value = storage?.getItem(`${FOLDER_KEY_PREFIX}${toolId}`) ?? null;
    return value && value.trim() !== "" ? value : null;
  } catch {
    return null;
  }
}

/** Remember `folder` as where tool `toolId` starts next time. */
export function rememberFolder(toolId: number, folder: string, storage: Storage | null = safeStorage()): void {
  try {
    storage?.setItem(`${FOLDER_KEY_PREFIX}${toolId}`, folder);
  } catch {
    // Storage disabled: the next launch offers the scratch folder again.
  }
}

/** The "your home folder (<path>)" / "the root of <path>" part of a
 *  home-folder or root refusal, or null for any other error. */
export function exposedRefusal(err: unknown): string | null {
  const text = err instanceof Error ? err.message : String(err);
  const at = text.indexOf(EXPOSED_LEAD);
  if (at < 0) return null;
  const rest = text.slice(at + EXPOSED_LEAD.length);
  const end = rest.indexOf(EXPOSED_TAIL);
  return end < 0 ? rest : rest.slice(0, end);
}

/** The native folder picker (null = cancelled). */
export type PickFolder = (title: string, start?: string) => Promise<string | null>;

/** Where a launch starts: a folder, or null for the scratch folder. */
export interface StartChoice {
  folder: string | null;
}

/**
 * Ask where a workspace agent starts: `offered` (the folder last chosen for
 * it) or, with none, the scratch folder, with Choose folder… / Start /
 * Cancel. Resolves the choice, or null when cancelled. A cancelled picker
 * goes back to the question.
 */
export async function chooseStartFolder(
  toolName: string,
  offered: string | null,
  scratch: string | null,
  pick: PickFolder,
  opts: { container?: HTMLElement } = {},
): Promise<StartChoice | null> {
  const where = offered ?? (scratch !== null ? `${scratch} (its own scratch folder)` : "its own scratch folder");
  for (;;) {
    const answer = await choiceDialog<"cancel" | "choose" | "start">(
      `Start ${toolName} in:\n${where}`,
      { label: "Cancel", value: "cancel" },
      [
        { label: "Choose folder…", value: "choose" },
        { label: "Start", value: "start" },
      ],
      opts,
    );
    if (answer === "cancel") return null;
    if (answer === "start") return { folder: offered };
    const picked = await pick("Choose the folder the agent starts in", offered ?? scratch ?? undefined);
    if (picked !== null) return { folder: picked };
  }
}

/** The answer to the home-folder warning. */
export type ExposedAnswer = { kind: "choose"; folder: string } | { kind: "anyway" };

/**
 * Warn before an agent starts in the home folder or at a root (`what`, from
 * {@link exposedRefusal}): Choose folder… / Start anyway / Cancel. Cancel is
 * the default answer. Resolves null when cancelled; a cancelled picker goes
 * back to the warning.
 */
export async function offerExposedStart(
  what: string,
  pick: PickFolder,
  opts: { container?: HTMLElement } = {},
): Promise<ExposedAnswer | null> {
  for (;;) {
    const answer = await choiceDialog<"cancel" | "choose" | "anyway">(
      `This agent will start in ${what} and can reach everything in it.`,
      { label: "Cancel", value: "cancel" },
      [
        { label: "Choose folder…", value: "choose" },
        { label: "Start anyway", value: "anyway" },
      ],
      opts,
    );
    if (answer === "cancel") return null;
    if (answer === "anyway") return { kind: "anyway" };
    const picked = await pick("Choose the folder the agent starts in");
    if (picked !== null) return { kind: "choose", folder: picked };
  }
}
