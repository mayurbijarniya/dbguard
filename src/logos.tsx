import { Bot, Database, HardDrive, Server } from "lucide-react";
import {
  siClaude, siClaudecode, siCursor, siDigitalocean, siGooglecloud, siMariadb, siMongodb, siMysql, siNeon,
  siOpencode, siPlanetscale, siPostgresql, siPrisma, siRailway, siRender, siSqlite, siSupabase, siTimescale, siZedindustries,
} from "simple-icons";
import type { Connection, Kind, Provider } from "./api";
import { MORE } from "./brands";
import antigravity from "./logos/antigravity.svg";
import gemini from "./logos/gemini.svg";

const PATHS: Record<string, string> = {
  sqlite: siSqlite.path, postgres: siPostgresql.path, mysql: siMysql.path, mariadb: siMariadb.path, mongodb: siMongodb.path,
  google: siGooglecloud.path, alloydb: siGooglecloud.path, supabase: siSupabase.path, neon: siNeon.path, atlas: siMongodb.path, planetscale: siPlanetscale.path,
  railway: siRailway.path, render: siRender.path, digitalocean: siDigitalocean.path, prisma: siPrisma.path, tiger: siTimescale.path,
  "claude-code": siClaudecode.path, "claude-desktop": siClaude.path, cursor: siCursor.path,
  opencode: siOpencode.path, zed: siZedindustries.path,
};
/** Each logo in its own colour. Black ones take on the colour of the text. */
const COLORS: Record<string, string> = {
  sqlite: "#0f80cc", postgres: "#4169e1", mysql: "#4479a1", mariadb: "#a5694f", mongodb: "#47a248", sqlserver: "#cc2927",
  google: "#4285f4", alloydb: "#4285f4", supabase: "#30b57c", neon: "#22b27f", atlas: "#47a248", digitalocean: "#0080ff", prisma: "#5a67d8",
  tiger: "#e8a200", aws: "#527fff", documentdb: "#c925d1", azure: "#0078d4", azuresql: "#0078d4", azuremongo: "#0078d4", aiven: "#ff3554",
  heroku: "#7056bf", crunchy: "#4169e1", ibm: "#1261fe", "claude-code": "#d97757", "claude-desktop": "#d97757",
  vscode: "#1f8ad2", kiro: "#9046ff", zed: "#084ccf",
};
const SAME: Record<string, string> = { azuremongo: "azure" };

/** Logos that need several colours at once. Both are from Google's own pages. */
const PICTURES: Record<string, string> = { gemini, antigravity };

export function Logo({ id, size = 20 }: { id: string; size?: number }) {
  if (id === "local") return <HardDrive size={size} aria-hidden />;
  if (id === "server") return <Server size={size} aria-hidden />;
  const picture = PICTURES[id];
  if (picture) return <img src={picture} width={size} height={size} alt="" className="shrink-0" />;
  const hex = COLORS[id];
  const color = hex && `light-dark(color-mix(in oklab, ${hex} 92%, black), color-mix(in oklab, ${hex} 72%, white))`;
  const more = MORE[SAME[id] ?? id];
  const path = PATHS[id] ?? more?.path;
  if (!path) return <Database size={size} aria-hidden style={{ color }} />;
  return <svg width={size} height={size} viewBox={PATHS[id] ? "0 0 24 24" : more?.box} fill="currentColor" fillRule="evenodd" aria-hidden className="shrink-0" style={{ color }}><path d={path} /></svg>;
}

const AGENTS: [string, string][] = [
  ["claude code", "claude-code"], ["claude", "claude-desktop"], ["codex", "codex"], ["cursor", "cursor"], ["visual studio code", "vscode"], ["vs code", "vscode"],
  ["vscode", "vscode"], ["gemini", "gemini"], ["devin", "devin"], ["windsurf", "devin"], ["antigravity", "antigravity"], ["kiro", "kiro"], ["opencode", "opencode"], ["zed", "zed"],
];
/** The logo of an agent by the name it gave. It can be any name, so this proves nothing. */
export function AgentLogo({ name, size = 16 }: { name: string; size?: number }) {
  const id = AGENTS.find(([part]) => name.toLowerCase().includes(part))?.[1];
  return id ? <Logo id={id} size={size} /> : <Bot size={size} className="shrink-0" aria-hidden />;
}

export const KINDS: Record<Kind, { label: string; port: number }> = {
  sqlite: { label: "SQLite", port: 0 },
  postgres: { label: "PostgreSQL", port: 5432 },
  mysql: { label: "MySQL", port: 3306 },
  mariadb: { label: "MariaDB", port: 3306 },
  mongodb: { label: "MongoDB", port: 27017 },
  sqlserver: { label: "SQL Server", port: 1433 },
};

/** Which entry of the provider list a saved database belongs to. */
export function providerOf(providers: Provider[], kind: Kind, target: Connection["target"]): Provider | undefined {
  const byId = (id: string) => providers.find((p) => p.id === id);
  if (kind === "sqlite") return byId("sqlite");
  if (target.googleInstance) return byId(target.googleInstance.startsWith("projects/") ? "alloydb" : "google");
  const host = target.host.toLowerCase();
  return providers.find((p) => p.kinds.includes(kind) && p.hosts.some((end) => host.endsWith(end)))
    ?? byId(/^(localhost|127\.0\.0\.1|::1|\/.*)$/.test(host) && !target.ssh ? "local" : "server");
}
