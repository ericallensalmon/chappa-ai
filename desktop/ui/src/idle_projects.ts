// Which collapsed project rows the sidebar's projects part lists. With
// several projects open, the rows of projects with nothing running take most
// of the part and push the busy ones apart; so, unless the setting is off, a
// row shows only while its project has something going on. The rest stay one
// click away: their chips in the picker bar, the filter box, and the
// trailing "N idle projects" line that unfolds them.
//
// The expanded (selected) project never reaches this module: it renders as
// the full project section, so it always shows, idle or not. A project that
// goes idle while selected keeps showing until another one is selected, and
// only then folds away with the others.
//
// Kept out of app.ts: the rule is a pure function with its own tests.

/** One collapsed open project, as the rows know it. */
export interface ProjectRowCandidate {
  id: number;
  name: string;
  /** Something running (a command, a live terminal or agent), or the project
   *  needs attention (a bell, an agent waiting on the person). */
  active: boolean;
}

export interface ProjectRowsInput {
  /** The collapsed open projects, in list order. */
  candidates: readonly ProjectRowCandidate[];
  /** The setting: hide the idle rows. Off lists every row (and no filter). */
  hideIdle: boolean;
  /** The "N idle projects" line was unfolded this session. */
  showIdle: boolean;
  /** The filter box's text. */
  filter: string;
}

export interface ProjectRowsPlan {
  /** The ids to list, in list order. */
  shown: number[];
  /** How many idle projects there are among the candidates. */
  idleCount: number;
  /** The trailing "N idle projects" line shows. */
  idleLine: boolean;
  /** The filter box shows. */
  filterBox: boolean;
}

/** A name matches when it holds the filter text, ignoring case and the
 *  filter's surrounding spaces. An empty filter matches everything. */
export function matchesProjectFilter(name: string, filter: string): boolean {
  const needle = filter.trim().toLowerCase();
  return needle === "" || name.toLowerCase().includes(needle);
}

/**
 * Plan the projects part's rows.
 *
 * - Setting off: every row, no idle line, no filter box (the list as before).
 * - Filter text: every row whose name matches, active or idle, so typing a
 *   name reveals a hidden project; the idle line steps aside meanwhile.
 * - Otherwise: the active rows, plus the idle ones once unfolded.
 *
 * The filter box shows while there is an idle project to reveal, or while it
 * holds text; it never comes and goes with what the typing matches, so the
 * box does not move under the person's hands.
 */
export function planProjectRows(i: ProjectRowsInput): ProjectRowsPlan {
  const idleCount = i.candidates.filter((c) => !c.active).length;
  if (!i.hideIdle) {
    return { shown: i.candidates.map((c) => c.id), idleCount, idleLine: false, filterBox: false };
  }
  const filtering = i.filter.trim() !== "";
  const filterBox = idleCount > 0 || filtering;
  if (filtering) {
    return {
      shown: i.candidates.filter((c) => matchesProjectFilter(c.name, i.filter)).map((c) => c.id),
      idleCount,
      idleLine: false,
      filterBox,
    };
  }
  return {
    shown: i.candidates.filter((c) => c.active || i.showIdle).map((c) => c.id),
    idleCount,
    idleLine: idleCount > 0,
    filterBox,
  };
}

/** The idle line's text: what a click on it will do. */
export function idleLineLabel(idleCount: number, showIdle: boolean): string {
  if (showIdle) return idleCount === 1 ? "Hide 1 idle project" : `Hide ${idleCount} idle projects`;
  return idleCount === 1 ? "1 idle project" : `${idleCount} idle projects`;
}
