import { expect, test } from "vitest";
import type { Agents, Backup, Change, Connection, Overview, Protection, Report } from "./api";
import { findings } from "./findings";

const now = 1_000_000_000_000;
const shop = {
  id: "1", name: "Shop", environment: "production", shownAs: "production", canBackUp: true, allowReads: false,
  target: { host: "db.example.com", tls: true },
  rules: { askWho: false, hideSecrets: true, rowsPerHour: 1000 },
} as Connection;
const overview = (askWho: boolean, canAskWho = true) => ({ settings: { askWho, paused: false }, canAskWho }) as Overview;
const agents = { agents: [{ name: "Codex", state: "on", installed: true, keptOut: null }] } as unknown as Agents;
const project = (part: Partial<Report>): Protection => ({
  servers: [], projects: [{ folder: "/a/app", problem: null, branch: null, frameworks: [], orms: [], deployments: [], docker: [], passwords: [], automatic: [], servers: [], home: null, away: false, ...part }],
});
const run = (part: Partial<Parameters<typeof findings>[0]>) => findings({ overview: overview(true), connections: [shop], changes: [], agents, backups: [], protection: project({}), now, ...part });
const titles = (level: string, part: Parameters<typeof run>[0]) => run(part).filter((f) => f.level === level).map((f) => f.title);

test("a safe setup has nothing to fix", () => {
  const backups = [{ connectionId: "1", createdAt: now - 1000, made: { compared: true } } as Backup];
  expect(titles("risk", { backups })).toEqual([]);
  expect(titles("look", { backups })).toEqual([]);
  expect(titles("good", { backups })).toHaveLength(4);
});

test("each gap is told", () => {
  expect(titles("risk", { overview: overview(false) })).toEqual(["Approvals do not ask who you are"]);
  expect(titles("risk", { overview: overview(true, false) })).toEqual(["DBGuard cannot ask who you are"]);
  expect(titles("risk", { overview: overview(false), connections: [{ ...shop, rules: { ...shop.rules, askWho: true } }] })).toEqual([]);
  expect(titles("risk", { changes: [{ status: "UNVERIFIED" } as Change] })[0]).toContain("1 change did not");
  expect(titles("risk", { connections: [{ ...shop, allowReads: true, rules: { ...shop.rules, hideSecrets: false } }] })[0]).toContain("secrets");
  expect(titles("risk", { connections: [{ ...shop, target: { ...shop.target, tls: false } }] })[0]).toContain("not encrypted");
  expect(titles("risk", { connections: [{ ...shop, target: { ...shop.target, tls: false, ssh: "me@server" } }] })).toEqual([]);
  expect(titles("look", { backups: [{ connectionId: "1", createdAt: now - 8 * 86_400_000 } as Backup] })[0]).toContain("older than a week");
  expect(titles("look", { connections: [{ ...shop, environment: null }] })[0]).toBe("Say what Shop is for");
});

test("asking for one database is enough for that one", () => {
  const own = { ...shop, rules: { ...shop.rules, askWho: true } };
  const other = { ...shop, id: "2", name: "Blog", shownAs: "local" } as Connection;
  expect(titles("good", { overview: overview(false), connections: [own, other] })).toContain("Approvals for Shop ask who you are");
  expect(run({ overview: overview(false, false), connections: [own, other] }).find((f) => f.level === "risk")?.text).toContain("No change to Shop can");
  expect(run({ overview: overview(false), connections: [own, { ...other, shownAs: "production" }] }).find((f) => f.level === "risk")?.text).toContain("a change to Blog.");
});

test("a branch that does not belong to the database is told", () => {
  expect(titles("look", { protection: project({ branch: "try-it", home: "1", away: true }) })).toContain("app is on the branch try-it");
  expect(titles("look", { protection: project({ branch: "main", home: "1" }) })).not.toContain("app is on the branch main");
});

test("ways around DBGuard in a project are told", () => {
  const found = run({ protection: { ...project({
    automatic: [{ file: "package.json, script build", command: "prisma migrate deploy", canDelete: false }, { file: "x.yml", command: "drizzle-kit push", canDelete: true }],
    passwords: [{ file: ".env", name: "DATABASE_URL", database: "Shop" }], servers: [{ file: ".mcp.json", name: "pg" }],
  }), servers: [["Cursor", "postgres"]] } });
  expect(found.filter((f) => f.level === "risk")).toHaveLength(4);
  expect(found.find((f) => f.title.includes("migrate deploy"))?.text).toContain("prisma migrate status");
  expect(found.some((f) => f.title.startsWith("No way around"))).toBe(false);
});
