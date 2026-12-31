// Item fields a source declares for automations. Dependency-free.
//
// A manifest declares them under `fields` ({"<name>": {"type": "<type>"}});
// each Work or PRs row carries their values under `fields`, each a record
// ({"<name>": {"value": ...}}) so more can be said about a value later
// without changing what a value is. The app reads a declared field as the
// routing fact `source.<name>`. It ignores a field that is not declared,
// and drops a value of the wrong type or over its cap (noting that in the
// automation run's audit); it never cuts one down. These helpers apply the
// same rules, so a source can check what it sends before the app drops it.

/** The caps the app holds field names and values to. */
export const NAME_MAX = 32;
export const FIELDS_MAX = 32;
export const TEXT_MAX = 256;
export const LIST_MAX = 32;
export const LIST_ITEM_MAX = 64;
export const SPEND_MAX_USD = 1_000_000;

/** The types a field may be declared as. `spend` is what the item's work
 *  elsewhere has cost so far, in US dollars: at most one per manifest, not
 *  a routing fact, counted against the person's daily automation spend. */
export const TYPES = ["text", "number", "flag", "list", "spend"];

const NAME = new RegExp(`^[a-z][a-z0-9_]{0,${NAME_MAX - 1}}$`);

/** A lowercase letter, then lowercase letters, digits and `_`. */
export function isFieldName(name) {
  return typeof name === "string" && NAME.test(name);
}

const bytes = (s) => Buffer.byteLength(s, "utf8");

/** What is wrong with a manifest's `fields` (empty: nothing). The app
 *  refuses the whole manifest for any of these. */
export function checkDeclarations(fields) {
  if (fields === undefined || fields === null) return [];
  if (typeof fields !== "object" || Array.isArray(fields)) return ["`fields` must be an object"];
  const out = [];
  const names = Object.keys(fields);
  if (names.length > FIELDS_MAX) out.push(`more than ${FIELDS_MAX} fields`);
  for (const name of names) {
    if (!isFieldName(name)) out.push(`\`${name}\` is not a field name`);
    if (!TYPES.includes(fields[name]?.type)) out.push(`\`fields.${name}.type\` must be one of ${TYPES.join(", ")}`);
  }
  if (names.filter((n) => fields[n]?.type === "spend").length > 1) out.push("more than one spend field");
  return out;
}

/** Why `value` is not a value of `type`, or null when it is. */
export function valueProblem(type, value) {
  switch (type) {
    case "text":
      return typeof value === "string" && bytes(value) <= TEXT_MAX ? null : `text of at most ${TEXT_MAX} bytes`;
    case "number":
      return Number.isSafeInteger(value) && value >= 0 ? null : "a whole number, not negative";
    case "flag":
      return typeof value === "boolean" ? null : "true or false";
    case "list":
      return Array.isArray(value) &&
        value.length <= LIST_MAX &&
        value.every((v) => typeof v === "string" && bytes(v) <= LIST_ITEM_MAX)
        ? null
        : `a list of at most ${LIST_MAX} texts of at most ${LIST_ITEM_MAX} bytes each`;
    case "spend":
      return typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= SPEND_MAX_USD
        ? null
        : `a number of US dollars, from 0 to ${SPEND_MAX_USD}`;
    default:
      return "a declared type";
  }
}

/** A field's record on a row. */
export function field(value) {
  return { value };
}

/**
 * Read a row's `fields` as the app will: `kept` the values it uses, by
 * name; `dropped` the declared ones it drops, with why; `ignored` the
 * names it does not look at because they are not declared.
 */
export function checkFields(declared, fields) {
  const out = { kept: {}, dropped: [], ignored: [] };
  if (fields === undefined || fields === null) return out;
  if (typeof fields !== "object" || Array.isArray(fields)) {
    out.dropped.push({ name: "*", why: "`fields` must be an object" });
    return out;
  }
  for (const [name, record] of Object.entries(fields)) {
    const type = declared?.[name]?.type;
    if (!type) {
      out.ignored.push(name);
      continue;
    }
    if (record === null || record?.value === null || record?.value === undefined) {
      if (record !== null && (typeof record !== "object" || Array.isArray(record))) {
        out.dropped.push({ name, why: "a field is a record with a `value`" });
      }
      continue;
    }
    const why = valueProblem(type, record.value);
    if (why) out.dropped.push({ name, why: `it must be ${why}` });
    else out.kept[name] = record.value;
  }
  return out;
}
