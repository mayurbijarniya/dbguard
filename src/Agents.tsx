import { useCallback, useEffect, useState } from "react";
import { type Agent, type Agents as AgentList, api } from "./api";
import { Logo } from "./logos";
import { Button, CopyBlock, Heading, Notice, Page, Rows, Setting, Toggle } from "./ui";

const short = (path: string) => path.replace(/^\/Users\/[^/]+/, "~");

function Item({ agent: a, blocked, onChange }: { agent: Agent; blocked: boolean; onChange: () => void }) {
  const [byHand, setByHand] = useState(false);
  const [done, setDone] = useState(false);
  const [error, setError] = useState("");
  const change = (on: boolean) => {
    setError("");
    api.connectAgent(a.id, on).then(() => { setDone(on); onChange(); }, (e) => { setError(String(e)); setByHand(true); });
  };
  const manual = byHand || !!a.byHand;
  return (
    <div className="px-4 py-3.5">
      <div className="flex items-center gap-4">
        <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-sunken"><Logo id={a.id} /></span>
        <div className="min-w-0 flex-1">
          <div className="font-medium">{a.name}</div>
          <div className="truncate text-soft">
            {a.state === "on" ? <span className="flex items-center gap-1.5 text-good"><i className="size-2 rounded-full bg-good" aria-hidden />Connected</span> : a.state === "moved" ? "Connected to an older place of DBGuard" : a.installed ? "Not connected" : "Not found on this computer"}
          </div>
        </div>
        {!a.byHand && <Button look="quiet" className="h-8 px-2.5" aria-expanded={manual} onClick={() => setByHand(!byHand)}>{byHand ? "Hide" : "By hand"}</Button>}
        {a.state === "on" ? <Button onClick={() => change(false)}>Disconnect</Button>
          : !a.byHand && <Button look={a.installed ? "solid" : "plain"} disabled={blocked} onClick={() => change(true)}>{a.state === "moved" ? "Repair" : "Connect"}</Button>}
      </div>
      {done && a.state === "on" && <div className="mt-3"><Notice tone="good">Done. {a.then}</Notice></div>}
      {error && <div className="mt-3"><Notice tone="danger">{error}</Notice></div>}
      {a.byHand && <div className="mt-3"><Notice tone="change">{a.byHand}</Notice></div>}
      {manual && (
        <div className="mt-3">
          <p className="mb-1.5 text-soft">Add this to <code className="selectable font-mono text-[13px]">{short(a.file)}</code></p>
          <CopyBlock text={a.lines} />
        </div>
      )}
    </div>
  );
}

export const EXAMPLE = "Use dbguard to look at my databases, then remove the customers who have not ordered since 2023.";

const MIGRATION = "Use dbguard to propose the pending migrations of this project for my production database.";

export function Agents({ onProtection }: { onProtection: () => void }) {
  const [list, setList] = useState<AgentList | null>(null);
  const [error, setError] = useState("");
  const load = useCallback(() => { api.agents().then((l) => { setList(l); setError(""); }, (e) => setError(String(e))); }, []);
  useEffect(() => {
    load();
    window.addEventListener("focus", load); // the files can change outside
    return () => window.removeEventListener("focus", load);
  }, [load]);
  const here = list?.agents.filter((a) => a.installed || a.state !== "off") ?? [];
  const others = list?.agents.filter((a) => !here.includes(a)) ?? [];
  const guarded = list?.agents.find((a) => a.keptOut !== null && a.installed);
  const items = (agents: Agent[]) => agents.map((a) => <Item key={a.id} agent={a} blocked={!!list?.problem} onChange={load} />);
  return (
    <Page title="Agents" intro="Connect the AI tools you use. They can then propose changes, and only you can approve them.">
      <div className="space-y-10">
        {error && <Notice tone="danger">{error}</Notice>}
        {list?.problem && <Notice tone="danger">{list.problem}</Notice>}
        {list && (
          <section>
            <Heading>On this computer</Heading>
            {here.length > 0 ? <Rows>{items(here)}</Rows> : <p className="text-soft">No known AI tool was found. Any tool that supports MCP can use DBGuard. Start with one from the list below.</p>}
            {others.length > 0 && (
              <details className="mt-3">
                <summary className="w-fit rounded-md px-1 text-soft hover:text-ink">Other tools ({others.length})</summary>
                <div className="mt-3"><Rows>{items(others)}</Rows></div>
              </details>
            )}
          </section>
        )}
        <section>
          <Heading>Try it</Heading>
          <p className="mb-2 text-soft">Say something like this to your agent:</p>
          <CopyBlock text={EXAMPLE} />
          <p className="mt-5 mb-2 text-soft">For a project with Prisma, Drizzle or Supabase migrations. Turn on migrations for the database under Databases first:</p>
          <CopyBlock text={MIGRATION} />
        </section>
        <section>
          <Heading>Keep agents from going around DBGuard</Heading>
          <Rows>
            {guarded && (
              <Setting title="Keep Claude Code out of DBGuard's folders" control={<Toggle label="Keep Claude Code out of DBGuard's folders" on={!!guarded.keptOut} onChange={(on) => api.keepAgentOut(on).then(load, (e) => setError(String(e)))} />}>
                Adds rules to its settings, so that its file tools cannot open or edit your history and safety copies.
              </Setting>
            )}
            <Setting title="Look for ways around DBGuard" control={<Button onClick={onProtection}>Open Protection</Button>}>
              Checks your projects for passwords, automatic migrations and other database tools.
            </Setting>
          </Rows>
          <ul className="mt-4 list-disc space-y-1 pl-5 text-soft">
            <li>Keep the real password only in DBGuard, and give your project a test database.</li>
            <li>Remove other database tools from the agent.</li>
            <li>An agent that runs commands as you can do what you can do. DBGuard makes that visible and recoverable, but cannot forbid it.</li>
          </ul>
        </section>
      </div>
    </Page>
  );
}
