import { PROOF_MISSING } from "./platform";
import type { Agents, Backup, Change, Connection, Overview, Protection } from "./api";
import { isExposed, plural } from "./format";

export interface Finding {
  level: "risk" | "look" | "good";
  title: string;
  text: string;
  /** The screen where it can be fixed. */
  go?: "databases" | "agents" | "settings" | "history";
}

const WEEK = 7 * 86_400_000;
export const folderName = (folder: string) => folder.split("/").filter(Boolean).at(-1) ?? folder;

/** What to write in the deployment instead of the command. */
function instead(command: string) {
  if (command.startsWith("prisma migrate") || command.startsWith("prisma db push")) return "Use “prisma migrate status” there instead. It stops the deployment until you approved the migrations in DBGuard.";
  return "Take it out, and approve the migrations in DBGuard before you deploy.";
}

export function findings({ overview, connections, changes, agents, backups, protection, now }: {
  overview: Overview; connections: Connection[]; changes: Change[]; agents: Agents | null; backups: Backup[]; protection: Protection | null; now: number;
}): Finding[] {
  const list: Finding[] = [];
  const add = (level: Finding["level"], title: string, text: string, go?: Finding["go"]) => list.push({ level, title, text, go });
  const s = overview.settings;
  const production = connections.filter((c) => c.shownAs === "production");

  const open = changes.filter((c) => ["UNKNOWN", "PARTLY", "UNVERIFIED"].includes(c.status));
  if (open.length) add("risk", `${plural(open.length, "change")} did not end cleanly`, "Open History, choose “Needs a look”, and read what was saved.", "history");

  // It can be on for all, or only for single databases.
  const unasked = s.askWho ? [] : production.filter((c) => !c.rules.askWho);
  const asked = connections.filter((c) => s.askWho || c.rules.askWho);
  if ((s.askWho || asked.length > 0) && !overview.canAskWho) add("risk", "DBGuard cannot ask who you are", `${s.askWho ? "Nothing" : `No change to ${asked.map((c) => c.name).join(", ")}`} can be approved. ${PROOF_MISSING}`, "settings");
  else if (s.askWho) add("good", "Every approval asks who you are", "Another program cannot press the button for you.");
  else if (unasked.length) add("risk", "Approvals do not ask who you are", `A program that controls the mouse could approve a change to ${unasked.map((c) => c.name).join(", ")}. Turn on “Ask who I am”.`, "settings");
  else if (asked.length) add("good", `Approvals for ${asked.map((c) => c.name).join(", ")} ask who you are`, asked.length === connections.length ? "Another program cannot press the button for you." : "The other databases are not production, and do not ask.");
  else add("look", "Approvals do not ask who you are", "Turn it on before you add a database that matters.", "settings");

  if (agents) {
    const on = agents.agents.filter((a) => a.state === "on");
    if (on.length) add("good", `${on.map((a) => a.name).join(", ")} ${on.length === 1 ? "uses" : "use"} DBGuard`, s.paused ? "Agents are paused right now." : "They can propose changes, and only you can approve them.");
    else add("look", "No agent is connected", "Agents work without DBGuard until you connect them.", "agents");
    if (agents.agents.some((a) => a.keptOut === false && a.installed)) add("look", "Claude Code can open DBGuard's folders", "Turn on the rule that keeps its file tools out.", "agents");
  }
  for (const [agent, name] of protection?.servers ?? []) add("risk", `${agent} also has the database tool “${name}”`, `It opens a database without DBGuard. Remove it from the settings of ${agent}.`);

  for (const c of connections) {
    if (!c.environment && c.shownAs === "production") add("look", `Say what ${c.name} is for`, "DBGuard treats it as production, because it is on another computer.", "databases");
    if (isExposed(c.target)) add("risk", `The connection to ${c.name} is not encrypted`, "Others on the network can read the rows. Turn on “Encrypt the connection” under Edit.", "databases");
    if (c.allowReads && !c.rules.hideSecrets) add("risk", `Agents can read secrets in ${c.name}`, "Turn on “Hide columns that look like secrets” under Limits.", "databases");
  }
  for (const c of production) {
    if (c.allowReads) add("look", `Agents can read rows of ${c.name}`, `Up to ${plural(c.rules.rowsPerHour, "row")} in an hour, sent to the company behind the agent. Turn it off if you do not need it.`, "databases");
    if (!c.canBackUp) continue;
    const newest = backups.filter((b) => b.connectionId === c.id).sort((a, b) => b.createdAt - a.createdAt)[0];
    if (newest && newest.createdAt > now - WEEK) add("good", `${c.name} has a recent backup`, newest.made.compared ? "It was restored once, and every value was the same." : "It was restored once, and its rows were counted.");
    else add("look", newest ? `The last backup of ${c.name} is older than a week` : `DBGuard has no backup of ${c.name}`, "Make one under Databases, let DBGuard make them by itself under Limits, or be sure that its service does.", "databases");
  }

  for (const p of protection?.projects ?? []) {
    const name = folderName(p.folder);
    if (p.problem) { add("look", `${name} could not be checked`, p.problem); continue; }
    const before = list.length;
    const home = connections.find((c) => c.id === p.home);
    if (p.away && home) add("look", `${name} is on the branch ${p.branch}`, `${home.name} is production, and this is not a branch for it. Check the branch before you approve a migration, or name it under Limits.`, "databases");
    for (const a of p.automatic) add(a.canDelete ? "risk" : "look", `${name} runs “${a.command}” by itself`, `Found in ${a.file}. ${a.canDelete ? "It can delete data without asking. " : ""}${instead(a.command)}`);
    for (const e of p.passwords) add(e.database ? "risk" : "look", `${name} has a database password in ${e.file}`, e.database ? `${e.name} opens ${e.database}, so an agent can go around DBGuard. Use a test database there.` : `An agent can read ${e.name}. Be sure that it opens only a test database.`);
    for (const o of p.servers) add("risk", `${name} gives agents the database tool “${o.name}”`, `Found in ${o.file}. It opens a database without DBGuard.`);
    if (list.length === before) add("good", `No way around DBGuard was found in ${name}`, "Its .env files, deployment files and agent settings were read.");
  }
  if (protection && protection.projects.length === 0) add("look", "No project was checked yet", "Add the folder of your app below. DBGuard looks for passwords and for deployments that run migrations.");
  return list;
}
