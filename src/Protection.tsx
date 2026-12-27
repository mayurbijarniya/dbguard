import { COMPUTER } from "./platform";
import { open } from "@tauri-apps/plugin-dialog";
import { CircleCheck, CircleDot, FolderPlus, GitBranch, TriangleAlert, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { type Agents, api, type Backup, type Change, type Connection, type Overview, type Protection as Checked } from "./api";
import { type Finding, findings, folderName } from "./findings";
import { plural } from "./format";
import { Button, EnvironmentTag, field, Heading, Notice, Page, Rows } from "./ui";

const LOOK = {
  risk: { icon: TriangleAlert, text: "text-danger", title: "Fix this" },
  look: { icon: CircleDot, text: "text-change", title: "Worth a look" },
  good: { icon: CircleCheck, text: "text-good", title: "In place" },
} as const;
const OPEN = { databases: "Open Databases", agents: "Open Agents", settings: "Open Settings", history: "Open History" };

function Group({ level, list, go }: { level: Finding["level"]; list: Finding[]; go: (s: NonNullable<Finding["go"]>) => void }) {
  const { icon: Icon, text, title } = LOOK[level];
  if (list.length === 0) return null;
  return (
    <section>
      <Heading>{title}</Heading>
      <Rows>
        {list.map((f) => (
          <div key={f.title + f.text} className="flex items-start gap-3 px-4 py-3.5">
            <Icon size={18} className={`mt-px shrink-0 ${text}`} aria-hidden />
            <div className="selectable min-w-0 flex-1"><div className="font-medium break-words">{f.title}</div><div className="break-words text-soft">{f.text}</div></div>
            {f.go && <Button className="h-8 px-2.5" onClick={() => go(f.go!)}>{OPEN[f.go]}</Button>}
          </div>
        ))}
      </Rows>
    </section>
  );
}

/** Everything that decides how safe the databases are, in one place. */
export function Protection({ overview, connections, onChange, go }: { overview: Overview; connections: Connection[]; onChange: () => void; go: (s: NonNullable<Finding["go"]>) => void }) {
  const [agents, setAgents] = useState<Agents | null>(null);
  const [backups, setBackups] = useState<Backup[]>([]);
  const [checked, setChecked] = useState<Checked | null>(null);
  const [changes, setChanges] = useState<Change[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const folders = overview.settings.projects;
  const wanted = folders.join("\n");
  const load = useCallback(() => {
    setBusy(true);
    Promise.all([api.agents(), api.backups(), api.protection(), api.search({ text: "", status: ["UNKNOWN", "PARTLY", "UNVERIFIED"], database: "", agent: "", since: 0, limit: 100 })])
      .then(([a, b, c, d]) => { setAgents(a); setBackups(b); setChecked(c); setChanges(d.changes); setError(""); }, (e) => setError(String(e)))
      .finally(() => setBusy(false));
  }, []);
  const homes = JSON.stringify(overview.settings.homes);
  useEffect(load, [load, wanted, homes]);
  // The branch or a file may have changed in the editor meanwhile.
  useEffect(() => { window.addEventListener("focus", load); return () => window.removeEventListener("focus", load); }, [load]);

  const save = (projects: string[]) => api.saveSettings({ ...overview.settings, projects }).then(onChange, (e) => setError(String(e)));
  const setHome = (folder: string, id: string) => {
    const { [folder]: _, ...others } = overview.settings.homes;
    void api.saveSettings({ ...overview.settings, homes: id ? { ...others, [folder]: id } : others }).then(onChange, (e) => setError(String(e)));
  };
  const add = async () => {
    const folder = await open({ title: "Choose a project folder", directory: true });
    if (folder && !folders.includes(folder)) await save([...folders, folder]);
  };
  const list = useMemo(() => findings({ overview, connections, changes, agents, backups, protection: checked, now: Date.now() }), [overview, connections, changes, agents, backups, checked]);
  const of = (level: Finding["level"]) => list.filter((f) => f.level === level);
  const risks = of("risk").length;
  return (
    <Page title={!checked ? "Protection" : risks ? `${plural(risks, "thing")} to fix` : "No known gaps"}
      intro="What stands between your agents and your data, and what could go around it. DBGuard can only see what is listed here."
      action={<Button busy={busy} onClick={load}>Check again</Button>}>
      <div className="space-y-10">
        {error && <Notice tone="danger">{error}</Notice>}
        {checked && <><Group level="risk" list={of("risk")} go={go} /><Group level="look" list={of("look")} go={go} /></>}
        <section>
          <div className="mb-3 flex items-end justify-between gap-4">
            <div><h2 className="text-[17px] font-semibold tracking-tight">Projects</h2><p className="text-soft">Folders with code that uses your databases. They are only read. Choose the database of each one, and DBGuard warns when its branch does not belong there.</p></div>
            <Button onClick={add}><FolderPlus size={16} />Add a project</Button>
          </div>
          {folders.length > 0 && (
            <Rows>
              {folders.map((folder) => {
                const p = checked?.projects.find((r) => r.folder === folder);
                const home = connections.find((c) => c.id === overview.settings.homes[folder]);
                const facts = p ? [...p.frameworks, ...p.orms, ...p.deployments.map((d) => `deployed with ${d}`), ...p.docker.map((d) => `${d} in Docker`)] : [];
                return (
                  <div key={folder} className="flex items-center gap-3 px-4 py-3">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-3 font-medium">{folderName(folder)}{p?.branch && <span className="flex min-w-0 items-center gap-1 font-normal text-soft"><GitBranch size={14} className="shrink-0" aria-label="Branch" /><span className="truncate font-mono text-[13px]">{p.branch}</span></span>}</div>
                      <div className="truncate text-soft" title={folder}>{facts.length ? facts.join(", ") : folder}</div>
                    </div>
                    {home && <EnvironmentTag environment={home.shownAs} />}
                    <select aria-label={`Database of ${folderName(folder)}`} className={`${field} w-44!`} value={home?.id ?? ""} onChange={(e) => setHome(folder, e.target.value)}>
                      <option value="">No database chosen</option>{connections.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                    </select>
                    <Button look="quiet" className="size-8 px-0!" aria-label={`Remove ${folderName(folder)}`} onClick={() => save(folders.filter((f) => f !== folder))}><X size={16} /></Button>
                  </div>
                );
              })}
            </Rows>
          )}
        </section>
        {checked && <Group level="good" list={of("good")} go={go} />}
        <p className="max-w-2xl text-soft">An agent that runs commands as you can do whatever you can do. No app on this {COMPUTER} can fully forbid that, so keep the real passwords only in DBGuard.</p>
      </div>
    </Page>
  );
}
