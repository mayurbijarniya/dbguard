import type { Backup, ChangeView, Connection, Environment, Status, TableView, Target, UserLink, Value } from "./api";

export const plural = (n: number, one: string, many = `${one}s`) =>
  `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;

export function showValue(value: Value | undefined): string {
  if (!value || value.type === "null") return "NULL";
  if (value.type === "blob") return `${plural(value.value.length, "byte")}`;
  // SQL Server writes 0.1 as 1.0000000000000001e-001, which is the same number.
  if (value.type === "real" && /e/i.test(value.value) && Number.isFinite(Number(value.value))) return String(Number(value.value));
  return value.value;
}

/** One link per line, such as `orders.customerId -> customers._id`. */
export function readLinks(text: string): UserLink[] {
  return text.split("\n").map((line) => line.trim()).filter(Boolean).map((line) => {
    const m = /^([^.\s]+)\.(\S+)\s*(?:->|→|=)\s*([^.\s]+)\.(\S+)$/.exec(line);
    if (!m) throw new Error(`Write each link like orders.customerId -> customers._id. This line is different: ${line}`);
    return { table: m[1]!, column: m[2]!, parent: m[3]!, parentColumn: m[4]! };
  });
}

export const writeLinks = (links: UserLink[]) => links.map((l) => `${l.table}.${l.column} -> ${l.parent}.${l.parentColumn}`).join("\n");

/** MongoDB requests are JSON, which is easier to read on several lines. For
 *  migration files, only the SQL in them. */
export function showStatement(text: string): string {
  try {
    const read = JSON.parse(text);
    if (Array.isArray(read?.migrations)) return read.migrations.map((m: { name: string; sql: string }) => `-- ${m.name}\n${m.sql.trim()}`).join("\n\n");
    return JSON.stringify(read, null, 2);
  } catch {
    return text;
  }
}

export const sameValue = (a?: Value, b?: Value) => JSON.stringify(a) === JSON.stringify(b);

export function timeLeft(expiresAt: number, now: number): string {
  const seconds = Math.max(0, Math.ceil((expiresAt - now) / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

/** What Approve will really do, in the button itself. */
export function approveLabel(tables: TableView[]): string {
  const total = (pick: (t: TableView) => number) => tables.reduce((n, t) => n + pick(t), 0);
  const parts = [
    [total((t) => t.deleted), "delete"],
    [total((t) => t.updated), "change"],
    [total((t) => t.inserted), "add"],
  ].filter(([n]) => n) as [number, string][];
  return `Approve and ${parts.map(([n, verb]) => `${verb} ${plural(n, "row")}`).join(", ")}`;
}

export const STATUS: Record<Status, { label: string; tone: "plain" | "accent" | "danger" | "change" }> = {
  RECEIVED: { label: "Received", tone: "plain" },
  PREVIEWING: { label: "Previewing", tone: "accent" },
  WAITING: { label: "Waiting", tone: "accent" },
  APPLYING: { label: "Saving", tone: "accent" },
  APPLIED: { label: "Applied", tone: "plain" },
  UNDONE: { label: "Undone", tone: "plain" },
  REJECTED: { label: "Rejected", tone: "plain" },
  EXPIRED: { label: "Expired", tone: "plain" },
  BLOCKED: { label: "Blocked", tone: "change" },
  CONFLICT: { label: "Conflict", tone: "change" },
  FAILED: { label: "Failed", tone: "danger" },
  UNKNOWN: { label: "Not known", tone: "danger" },
  PARTLY: { label: "Partly saved", tone: "danger" },
  UNVERIFIED: { label: "Saved, but different", tone: "danger" },
};

/** The summary was written before the decision. This says it as it is now. */
export function told(text: string, status: Status): string {
  const [be, point] = ({
    APPLIED: ["was", "pointed"], UNDONE: ["was", "pointed"],
    UNKNOWN: ["may have been", "may point"], PARTLY: ["may have been", "may point"], UNVERIFIED: ["may have been", "may point"],
    REJECTED: ["would have been", "would have pointed"], EXPIRED: ["would have been", "would have pointed"], CONFLICT: ["would have been", "would have pointed"], FAILED: ["would have been", "would have pointed"], BLOCKED: ["would have been", "would have pointed"],
  } as Partial<Record<Status, [string, string]>>)[status] ?? [];
  if (!be) return text;
  const verb = (count: string) => (be === "was" && count !== "1" ? "were" : be);
  return text
    .replace(/(\d[\d,.]*)( [^.]*?) will (also )?be /g, (_, n: string, what: string, also = "") => (be === "was" ? `${n}${what} ${verb(n)} ${also}` : `${n}${what} ${be.replace(/^(\w+)/, `$1${also ? " also" : ""}`)} `))
    .replace(/ will (also )?point to nothing/g, (_, also = "") => ` ${also}${point} to nothing`);
}

export const ENVIRONMENT: Record<Environment, { label: string; tone: "plain" | "accent" | "danger" | "change" }> = {
  local: { label: "Local", tone: "plain" },
  development: { label: "Development", tone: "accent" },
  preview: { label: "Preview", tone: "accent" },
  staging: { label: "Staging", tone: "change" },
  production: { label: "Production", tone: "danger" },
};

export function showSize(bytes: number): string {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

export function ago(time: number, now: number): string {
  const minutes = Math.floor((now - time) / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${plural(minutes, "minute")} ago`;
  if (minutes < 48 * 60) return `${plural(Math.floor(minutes / 60), "hour")} ago`;
  return `${plural(Math.floor(minutes / 60 / 24), "day")} ago`;
}

/** Whether others on the network could read what goes to this database. */
export function isExposed(t: Target): boolean {
  const here = !t.host || t.host.startsWith("/") || ["localhost", "127.0.0.1", "::1"].includes(t.host);
  return !here && !t.tls && !t.srv && !t.ssh && !t.awsInstance && !t.googleInstance;
}

const deletesData = (c: ChangeView) => c.tables.some((t) => t.deleted > 0) || !!c.migration?.lossy;
const cannotUndo = (c: ChangeView) => !!c.migration && !c.migration.undoable;

export interface Risk { label: string; tone: "plain" | "change" | "danger"; why: string[] }

/** How careful to be, made only from what was measured. */
export function risk(change: ChangeView, connection: Connection | undefined): Risk {
  const production = !connection || connection.shownAs === "production";
  const deletes = deletesData(change);
  const forever = deletes && cannotUndo(change);
  const share = Math.max(0, ...change.tables.filter((t) => t.size).map((t) => (t.updated + t.deleted) / t.size!));
  const large = share > 0.5 && change.tables.some((t) => t.size && t.size > 10 && (t.updated + t.deleted) / t.size === share);
  const linked = change.tables.some((t) => t.linked && t.deleted > 0);
  const why = [
    forever ? "it deletes data that Undo cannot bring back" : deletes ? "it deletes data" : cannotUndo(change) ? "it cannot be undone" : "",
    large ? "it touches more than half of a table" : "",
    linked ? "rows in linked tables go too" : change.impacts.length ? "links will lead nowhere" : "",
    production ? "this is production" : "",
  ].filter(Boolean);
  if (forever && production) return { label: "Critical risk", tone: "danger", why };
  if (forever || (production && (deletes || large))) return { label: "High risk", tone: "danger", why };
  if (deletes || large || cannotUndo(change) || production || change.impacts.length) return { label: "Medium risk", tone: "change", why };
  return { label: "Low risk", tone: "plain", why };
}

/** Whether a slip of the hand here would cost data for good. */
export const needsName = (change: ChangeView, connection: Connection | undefined) => risk(change, connection).label === "Critical risk";

/** What to do when a change did not end well. */
export function steps(change: ChangeView): string[] {
  const place = change.migration ? "structure" : "rows";
  switch (change.status) {
    case "UNKNOWN": return [
      "Be sure that the database can be reached again.",
      `Press “Check the real ${place}”. DBGuard compares them with what it kept, and says whether the change was saved.`,
      "Do not send the change again before that. It could be saved twice.",
    ];
    case "PARTLY": return [
      "Stop the deployment, because your app may expect the new structure.",
      "The message above says which steps were saved. They stay saved.",
      "Ask your agent for a new change with only the steps that are missing, or restore a backup as a new database and compare.",
    ];
    case "UNVERIFIED": return [
      "The change is saved, so do not send it again.",
      `Look at the ${place} in the database and compare them with the preview below. Something else may have changed them at the same time.`,
      "If they are wrong and a backup was made first, restore it as a new database and copy back what is missing.",
    ];
    case "CONFLICT": return ["Nothing was changed.", "Ask your agent to send the change again. The new preview then shows the data as it is now."];
    case "FAILED": return ["Nothing was changed.", "Read the message above. Ask your agent to correct the change, and to send it again."];
    case "EXPIRED": return ["Nothing was changed.", "Ask your agent to send it again. In Settings, you can let changes wait longer."];
    default: return [];
  }
}

/** Takes out what may be private, so that the rest can be sent to somebody. */
export const redact = (text: string) => text
  .replace(/\b[a-z][a-z0-9+.-]*:\/\/\S+/gi, "[address]")
  .replace(/[\w.+-]+@[\w-]+(\.[\w-]+)+/g, "[email]")
  .replace(/'(?:[^']|'')*'/g, "'…'").replace(/"[^"]*"/g, '"…"').replace(/“[^”]*”/g, "“…”")
  .replace(/=\s*\([^)]*\)/g, "=(…)")
  .replace(/\/(?:Users|home)\/[^/\s]+/g, "~")
  .replace(/\b(?:\d{1,3}\.){3}\d{1,3}\b/g, "[ip]")
  .replace(/\d{5,}/g, "…");

/** For a bug report: no statement and no row. The user sees it before copying. */
export function details(change: ChangeView, connection: Connection | undefined, version: string): string {
  const count = (pick: (t: TableView) => number) => change.tables.reduce((n, t) => n + pick(t), 0);
  return [
    `DBGuard ${version}`,
    `Change ${change.id}`,
    `Result: ${STATUS[change.status].label}`,
    `Database: ${connection ? `${connection.kind}, ${ENVIRONMENT[connection.shownAs].label.toLowerCase()}` : "removed"}`,
    `Sent: ${new Date(change.createdAt).toISOString()}`,
    ...(change.finishedAt ? [`Ended: ${new Date(change.finishedAt).toISOString()}`] : []),
    change.migration ? `Migration: ${plural(change.migration.steps.length, "step")}, ${change.migration.lossy ? "deletes data" : "keeps data"}` : `Rows: ${count((t) => t.deleted)} deleted, ${count((t) => t.updated)} changed, ${count((t) => t.inserted)} added in ${plural(change.tables.length, "table")}`,
    ...(change.message ? [`Message: ${redact(change.message)}`] : []),
  ].join("\n");
}

export interface Fact { label: string; value: string; more?: string; tone?: "danger" | "change" | "good" }

/** What somebody has to know before they press Approve, in four short facts. */
export function facts(change: ChangeView, connection: Connection | undefined, backups: Backup[], backUp: boolean): Fact[] {
  const m = change.migration;
  const place: Fact = connection
    ? { label: "Environment", value: ENVIRONMENT[connection.shownAs].label, more: connection.environment ? undefined : "guessed from its address", tone: connection.shownAs === "production" ? "danger" : undefined }
    : { label: "Environment", value: "Not known", more: "removed from DBGuard" };

  const touched = change.tables.reduce((n, t) => n + t.inserted + t.updated + t.deleted, 0);
  const shares = change.tables.filter((t) => t.size && t.updated + t.deleted > 0).map((t) => ({ table: t.table, share: (t.updated + t.deleted) / t.size! }));
  const most = shares.sort((a, b) => b.share - a.share)[0];
  const percent = most && (most.share < 0.01 ? "less than 1%" : `${Math.round(most.share * 100)}%`);
  const size: Fact = m
    ? { label: "Size", value: plural(m.changes.length, "structure change"), more: m.lossy ? "deletes data" : m.steps.some((s) => s.rows) ? "also writes rows" : undefined, tone: m.lossy ? "danger" : undefined }
    : { label: "Size", value: plural(touched, "row"), more: most && `${percent} of ${most.table}`, tone: most && most.share > 0.1 ? "change" : undefined };

  const kept = m ? "tried on the copy" : "the original rows are kept";
  const undo: Fact = { label: "Undo", ...(
    change.status === "UNDONE" ? { value: "Already undone" }
    : m && !m.undoable ? { value: "Not possible", tone: "danger" as const }
    : change.status === "WAITING" || change.status === "APPLYING" ? { value: "Expected to work", more: kept, tone: "good" as const }
    : change.status === "APPLIED" && change.canUndo ? change.message ? { value: "Refused last time", more: "see the message below", tone: "change" as const } : { value: "Available", more: "unless the data changed since", tone: "good" as const }
    : change.status === "APPLIED" ? { value: "Not available", more: connection ? undefined : "the database was removed", tone: "change" as const }
    : ["UNKNOWN", "PARTLY", "UNVERIFIED"].includes(change.status) ? { value: "Not available", more: "see what to do below", tone: "danger" as const }
    : { value: "Nothing to undo", more: "nothing was saved" }) };

  const made = backups.find((b) => b.changeId === change.id);
  const forced = !!connection?.rules?.mustBackUp && deletesData(change);
  const backup: Fact = { label: "Backup", ...(
    made ? { value: made.made?.compared ? "Made and compared" : "Made and counted", more: new Date(made.createdAt).toLocaleString([], { dateStyle: "medium", timeStyle: "short" }), tone: "good" as const }
    : change.status !== "WAITING" ? { value: "None by DBGuard" }
    : backUp ? { value: "Made first", more: "nothing is saved without it", tone: "good" as const }
    : cannotUndo(change) && !connection?.canBackUp ? { value: "Make your own", more: "DBGuard cannot do it here", tone: "danger" as const }
    : cannotUndo(change) || forced ? { value: "None by DBGuard", tone: "danger" as const }
    : { value: "None", more: "Undo is the only way back" }) };
  return [place, size, undo, backup];
}
