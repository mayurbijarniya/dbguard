import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import * as icons from "simple-icons";
import { MORE } from "../src/brands.ts";
import { DOWNLOADS, GITHUB, link, SITE, type System } from "./src/site.ts";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));
const { version } = JSON.parse(readFileSync(here("../package.json"), "utf8")) as { version: string };

const row = (d: (typeof DOWNLOADS)[number]) => `<li><a href="${link(d.file)}" data-file="${d.file}">
  <span><b>${d.title}</b><small>${d.for}</small></span><span class="end"><small data-size></small><span data-word>Download</span></span></a></li>`;

const own = (key: string) => { const b = MORE[key]; if (!b) throw new Error(`no logo for ${key}`); return b; };
const plain = (i: { path: string }) => ({ box: "0 0 24 24", path: i.path });
const LOGOS = {
  databases: [["PostgreSQL", plain(icons.siPostgresql)], ["MySQL", plain(icons.siMysql)], ["MariaDB", plain(icons.siMariadb)], ["SQLite", plain(icons.siSqlite)], ["MongoDB", plain(icons.siMongodb)], ["SQL Server", own("sqlserver")], ["Supabase", plain(icons.siSupabase)], ["Neon", plain(icons.siNeon)]],
  agents: [["Claude Code", plain(icons.siClaudecode)], ["Codex", own("codex")], ["Cursor", plain(icons.siCursor)], ["VS Code", own("vscode")], ["Antigravity CLI", own("antigravity")], ["Devin", own("devin")], ["Zed", plain(icons.siZedindustries)], ["OpenCode", plain(icons.siOpencode)]],
} satisfies Record<string, [string, { box: string; path: string }][]>;
const logos = (kind: keyof typeof LOGOS) => LOGOS[kind].map(([name, l]) =>
  `<li><svg viewBox="${l.box}" aria-hidden="true"><path fill-rule="evenodd" d="${l.path}"/></svg>${name}</li>`).join("");

/** The table in the story. The statement there deletes everyone whose last order is older than 2024. */
const CUSTOMERS = [["Ana Costa", "2026-11-02"], ["Ben Okafor", "2022-03-14"], ["Chloe Martin", "2026-12-01"], ["Dev Shah", "2021-08-30"], ["Elin Berg", "2026-09-19"], ["Farid Aziz", "2023-05-06"], ["Grace Kim", "2026-12-20"]] as const;
const rows = CUSTOMERS.map(([name, last], i) => `<p${last < "2024-01-01" ? ` class="old" style="--i:${i}"` : ""}><span>${name}</span><span>${last}</span></p>`).join("");

/** The 312 people in the scene with the test users: 12 rows of 26. */
const people = Array.from({ length: 12 }, (_, i) => `<i style="--r:${(i * 5) % 12}"></i>`).join("");

/** Fills the pages while they are built, so that they are complete without scripts. */
const fill: Plugin = {
  name: "fill",
  transformIndexHtml: { order: "pre", handler: (html) => html.replace(/\{\{(\w+)(?::(\w+))?\}\}/g, (all, what: string, of: string) => {
    if (what === "downloads") return DOWNLOADS.filter((d) => d.system === (of as System)).map(row).join("");
    if (what === "logos") return logos(of as keyof typeof LOGOS);
    const simple: Record<string, string> = { site: SITE, github: GITHUB, version, rows, people, year: String(new Date().getFullYear()) };
    const value = simple[what];
    if (value === undefined) throw new Error(`${all} is not known`);
    return value;
  }) },
};

export default defineConfig({
  root: here("."),
  plugins: [fill],
  clearScreen: false,
  build: {
    outDir: here("../dist-website"), emptyOutDir: true, target: "es2022", modulePreload: false,
    rolldownOptions: { input: { index: here("index.html"), missing: here("404.html") } },
  },
});
