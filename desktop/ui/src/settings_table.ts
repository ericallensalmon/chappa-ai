// The settings lists whose rows line up in columns. The list is one grid and
// every row lays its cells on the list's columns, so a value starts at the
// same place in every row whatever the others hold. A row always has all its
// cells: one with nothing to show keeps its place, and a column no row uses
// takes no width (the space between columns belongs to the filled cells).

const SHEET = `
.chappa-table{display:grid;}
.chappa-table > *{grid-column:1 / -1;min-width:0;}
.chappa-table-row{display:grid;grid-column:1 / -1;grid-template-columns:subgrid;align-items:center;row-gap:4px;padding:6px 0;}
.chappa-table > .chappa-table-row + .chappa-table-row{border-top:1px solid var(--ui-border);}
.chappa-table-row > .chappa-table-row{padding:0;}
/* A line across all columns must not widen any of them. */
.chappa-table-row > :not(.chappa-table-cell):not(.chappa-table-row){grid-column:1 / -1;min-width:0;contain:inline-size;}
.chappa-table-cell{display:flex;align-items:center;gap:6px;min-width:0;box-sizing:border-box;padding-right:10px;}
.chappa-table-cell > *{max-width:100%;box-sizing:border-box;}
.chappa-table-cell[data-empty]{padding-right:0;}
.chappa-table-cell[data-cell="actions"]{justify-content:flex-end;flex-wrap:wrap;padding-right:0;}
.chappa-table[data-table="sources"]{grid-template-columns:fit-content(45%) auto minmax(0,1fr);}
.chappa-table[data-table="hosts"]{grid-template-columns:fit-content(40%) minmax(0,1fr) auto;}
.chappa-table[data-table="services"]{grid-template-columns:fit-content(40%) fit-content(30%) minmax(0,1fr);}
.chappa-table[data-table="mcp-agents"]{grid-template-columns:fit-content(40%) fit-content(20%) minmax(0,1fr);}
.chappa-table[data-table="mcp-outside"]{grid-template-columns:fit-content(40%) minmax(0,1fr) fit-content(50%);}
/* Agents: one line where there is room; else what the agent runs in and its
   protection share a second line, halves of the same width in every row; at
   the narrowest each of them and the buttons get a line of their own. */
.chappa-table-host{container-type:inline-size;}
.chappa-table[data-table="agents"]{grid-template-columns:auto fit-content(220px) fit-content(100px) fit-content(170px) fit-content(260px) fit-content(200px) fit-content(280px) minmax(max-content,1fr);}
.chappa-table[data-table="agents"] [data-cell="actions"]{flex-wrap:nowrap;}
@container (max-width:899px){
.chappa-table[data-table="agents"]{grid-template-columns:auto fit-content(220px) fit-content(100px) fit-content(170px) fit-content(160px) minmax(max-content,1fr);}
.chappa-table[data-table="agents"] [data-cell="tags"]{grid-area:1 / 5;}
.chappa-table[data-table="agents"] [data-cell="actions"]{grid-area:1 / 6;}
.chappa-table[data-table="agents"] [data-cell="runtime"]{grid-area:2 / 2 / 3 / -1;width:50%;contain:inline-size;}
.chappa-table[data-table="agents"] [data-cell="protection"]{grid-area:2 / 2 / 3 / -1;width:50%;justify-self:end;contain:inline-size;}
}
@container (max-width:479px){
.chappa-table[data-table="agents"]{grid-template-columns:auto fit-content(220px) fit-content(100px) fit-content(170px) fit-content(160px) minmax(0,1fr);}
.chappa-table[data-table="agents"] [data-cell="runtime"]{width:100%;}
.chappa-table[data-table="agents"] [data-cell="protection"]{grid-area:3 / 2 / 4 / -1;width:100%;}
.chappa-table[data-table="agents"] [data-cell="actions"]{grid-area:4 / 1 / 5 / -1;flex-wrap:wrap;contain:inline-size;}
}
`;

let injected = false;

function injectStyles(): void {
  if (injected) return;
  injected = true;
  const el = document.createElement("style");
  el.textContent = SHEET;
  document.head.appendChild(el);
}

/** Make `list` the grid whose columns its rows share. */
export function asTable(list: HTMLElement, name: "agents" | "sources" | "hosts" | "services" | "mcp-agents" | "mcp-outside"): void {
  injectStyles();
  list.classList.add("chappa-table");
  list.dataset.table = name;
}

/** One column's place in a row, there whether or not it has anything to
 *  show. A part switched off with `display:none` counts as nothing. */
export function tableCell(name: string, ...parts: HTMLElement[]): HTMLDivElement {
  const cell = document.createElement("div");
  cell.className = "chappa-table-cell";
  cell.dataset.cell = name;
  if (parts.every((p) => p.style.display === "none")) cell.dataset.empty = "";
  cell.append(...parts);
  return cell;
}

/** A row of cells; anything else added to it is a line across them all. */
export function tableRow(...cells: HTMLElement[]): HTMLDivElement {
  const row = document.createElement("div");
  row.className = "chappa-table-row";
  row.append(...cells);
  return row;
}
