import { Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api, type Found, type Status } from "./api";
import { AgentLogo } from "./logos";
import { plural, showStatement, told } from "./format";
import { Button, field, Notice, Page, StatusTag } from "./ui";

const day = (time: number) => new Date(time).toLocaleDateString([], { weekday: "long", month: "long", day: "numeric", year: new Date(time).getFullYear() === new Date().getFullYear() ? undefined : "numeric" });
const RESULTS: { label: string; of: Status[] }[] = [
  { label: "Every result", of: [] },
  { label: "Applied", of: ["APPLIED"] },
  { label: "Undone", of: ["UNDONE"] },
  { label: "Rejected or expired", of: ["REJECTED", "EXPIRED"] },
  { label: "Blocked", of: ["BLOCKED"] },
  { label: "Needs a look", of: ["CONFLICT", "FAILED", "UNKNOWN", "PARTLY", "UNVERIFIED"] },
];
const TIMES: [string, number][] = [["Any time", 0], ["Last 24 hours", 1], ["Last 7 days", 7], ["Last 30 days", 30]];
const PAGE = 100;
const MOST = 5000;

/** Searches the whole history on the disk, not only what the app holds. */
export function History({ version, start, focus, onOpen }: { version: number; start: string; focus: number; onOpen: (id: string) => void }) {
  const [text, setText] = useState(start);
  const [found, setFound] = useState<Found | null>(null);
  const [error, setError] = useState("");
  const [result, setResult] = useState(0);
  const [database, setDatabase] = useState("");
  const [agent, setAgent] = useState("");
  const [within, setWithin] = useState(0);
  const [limit, setLimit] = useState(PAGE);
  const search = useRef<HTMLInputElement>(null);
  const ready = !!found;
  useEffect(() => { if (focus && ready) search.current?.focus(); }, [focus, ready]);

  useEffect(() => {
    let old = false;
    const wanted = { text: text.trim(), status: RESULTS[result]!.of, database, agent, since: within ? Date.now() - within * 86_400_000 : 0, limit };
    const timer = setTimeout(() => api.search(wanted).then((f) => { if (!old) { setFound(f); setError(""); } }, (e) => { if (!old) setError(String(e)); }), text ? 150 : 0);
    return () => { old = true; clearTimeout(timer); };
  }, [text, result, database, agent, within, limit, version]);
  if (!found) return <Page title="History">{error && <Notice tone="danger">{error}</Notice>}</Page>;
  const { databases: names, agents, changes: list, total } = found;
  const filtered = !!(text.trim() || result || database || agent || within);
  const days = Map.groupBy(list, (c) => day(c.createdAt));
  return (
    <Page title="History" intro="Every change that agents sent, and what became of it.">
      {error && <div className="mb-4"><Notice tone="danger">{error}</Notice></div>}
      {names.length === 0 ? (
        <div className="rounded-xl border border-dashed border-soft/40 px-6 py-12 text-center">
          <p className="text-[16px] font-medium">Nothing here yet</p>
          <p className="mx-auto mt-1 max-w-sm text-soft">Each change an agent sends is kept here, so you can look back or undo it.</p>
        </div>
      ) : (
        <>
          <div className="mb-6 flex flex-wrap gap-2">
            <div className="relative min-w-full flex-1">
              <Search size={16} className="absolute top-2.5 left-3 text-soft" aria-hidden />
              <input ref={search} className={`${field} pl-9`} value={text} onChange={(e) => setText(e.target.value)} placeholder="Search statements, agents and reasons" aria-label="Search history" />
            </div>
            <select aria-label="Result" className={`${field} w-48!`} value={result} onChange={(e) => setResult(Number(e.target.value))}>{RESULTS.map((r, i) => <option key={r.label} value={i}>{r.label}</option>)}</select>
            {names.length > 1 && <select aria-label="Database" className={`${field} w-44!`} value={database} onChange={(e) => setDatabase(e.target.value)}><option value="">Every database</option>{names.map((n) => <option key={n}>{n}</option>)}</select>}
            {agents.length > 1 && <select aria-label="Agent" className={`${field} w-44!`} value={agent} onChange={(e) => setAgent(e.target.value)}><option value="">Every agent</option>{agents.map((n) => <option key={n}>{n}</option>)}</select>}
            <select aria-label="Time" className={`${field} w-40!`} value={within} onChange={(e) => setWithin(Number(e.target.value))}>{TIMES.map(([label, n]) => <option key={label} value={n}>{label}</option>)}</select>
          </div>
          <p role="status" className="sr-only">{plural(total, "change")}</p>
          {filtered && total > 0 && <p className="mb-4 text-soft">{plural(total, "change")} found</p>}
          {total === 0 && <p className="text-soft">No change matches. <button type="button" className="font-medium text-accent" onClick={() => { setText(""); setResult(0); setDatabase(""); setAgent(""); setWithin(0); }}>Show all</button></p>}
        </>
      )}
      {[...days].map(([name, ofDay]) => (
        <section key={name} className="mb-8">
          <h2 className="mb-2 text-soft">{name}</h2>
          <ul className="overflow-hidden rounded-xl border border-line bg-raised">
            {ofDay.map((c) => (
              <li key={c.id} className="border-t border-line first:border-t-0">
                <button type="button" onClick={() => onOpen(c.id)} className="grid w-full grid-cols-[minmax(0,1fr)_150px_72px] items-center gap-4 px-4 py-3 text-left -outline-offset-2 hover:bg-sunken">
                  <span className="min-w-0">
                    <span className="block truncate font-medium">{told(c.summary, c.status) || c.message || c.statement}</span>
                    <span className="flex items-center gap-1.5 text-soft"><AgentLogo name={c.agent} size={14} /><span className="truncate">{c.agent} on {c.connectionName} <code className="ml-1 font-mono text-[13px]">{showStatement(c.statement).slice(0, 200)}</code></span></span>
                  </span>
                  <StatusTag status={c.status} />
                  <span className="text-right text-soft tabular-nums">{new Date(c.createdAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}</span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      ))}
      {total > list.length && (limit < MOST ? <Button onClick={() => setLimit(Math.min(MOST, limit * 2))}>Show older changes</Button> : <p className="text-soft">Search or filter to see the older ones.</p>)}
    </Page>
  );
}
