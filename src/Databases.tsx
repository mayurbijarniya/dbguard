import { ChevronRight, KeyRound, Pencil, Plus, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { api, type CheckUp, type Connection, type Provider, type Table, type Unsupported } from "./api";
import { CheckResult, DatabaseDialog } from "./AddDatabase";
import { Backups } from "./Backups";
import { ago, plural, readLinks, writeLinks } from "./format";
import { KINDS, Logo, providerOf } from "./logos";
import { RulesSheet } from "./RulesSheet";
import { Button, Confirm, EnvironmentTag, Field, Notice, Page, Toggle } from "./ui";

function Schema({ tables }: { tables: Table[] }) {
  if (tables.length === 0) return <p className="text-soft">This database has no tables yet.</p>;
  return (
    <div className="grid grid-cols-2 gap-x-8 gap-y-5">
      {tables.map((t) => (
        <div key={t.name} className="min-w-0">
          <h3 className="mb-1 truncate font-mono font-medium">{t.name}</h3>
          {t.columns.map((c) => {
            const link = t.links.find((l) => l.columns.includes(c.name));
            return (
              <div key={c.name} className="flex justify-between gap-3 border-t border-line py-1 font-mono text-[13px]">
                <span className="truncate">{c.primary_key && <KeyRound size={12} className="mr-1.5 inline" aria-label="Primary key" />}{c.name}</span>
                <span className="shrink-0 text-soft">{link ? `→ ${link.references_table}` : c.data_type.toLowerCase()}</span>
              </div>
            );
          })}
        </div>
      ))}
    </div>
  );
}

/** MongoDB has no foreign keys, so the user writes the links down. */
function Links({ connection, onChange }: { connection: Connection; onChange: () => void }) {
  const [text, setText] = useState(writeLinks(connection.target.links));
  const [status, setStatus] = useState<{ text: string; bad?: boolean }>({ text: "" });
  const save = async () => {
    try {
      await api.setLinks(connection.id, readLinks(text));
      setStatus({ text: "Saved" });
      onChange();
    } catch (e) {
      setStatus({ text: e instanceof Error ? e.message : String(e), bad: true });
    }
  };
  return (
    <div className="mt-6 border-t border-line pt-4">
      <Field label="Links between collections, one per line. DBGuard uses them to show what a change leaves behind.">
        <textarea className="w-full rounded-lg border border-line bg-page px-3 py-2 font-mono text-[13px] placeholder:text-soft/70" rows={3} value={text} onChange={(e) => { setText(e.target.value); setStatus({ text: "" }); }} placeholder="orders.customerId -> customers._id" />
      </Field>
      <div className="mt-2 flex items-center gap-3">
        <Button onClick={save}>Save links</Button>
        <span role="status" className={status.bad ? "text-danger" : "text-soft"}>{status.text}</span>
      </div>
    </div>
  );
}

function place(c: Connection) {
  const t = c.target;
  if (c.kind === "sqlite") return t.path;
  const server = t.googleInstance || `${t.host}${t.srv || t.host.startsWith("/") ? "" : `:${t.port}`}`;
  const through = t.ssh ? ` through ${t.ssh}` : t.awsInstance ? ` through ${t.awsInstance}` : "";
  return `${t.user && `${t.user}@`}${server}/${t.database}${through}`;
}

function useNow() {
  const [now, setNow] = useState(Date.now);
  useEffect(() => { const timer = setInterval(() => setNow(Date.now()), 30_000); return () => clearInterval(timer); }, []);
  return now;
}

/** What the last checks found, also after another screen was open. */
const health = new Map<string, { at: number; result: CheckUp | null; error: string }>();
const STALE = 60 * 60_000;

function Item({ connection: c, providers, unsupported, checks, onChange }: { connection: Connection; providers: Provider[]; unsupported: Unsupported[]; checks: number; onChange: () => void }) {
  const [tables, setTables] = useState<Table[] | null>(null);
  const [shown, setShown] = useState(false);
  const [last, setLast] = useState(() => health.get(c.id));
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const provider = providerOf(providers, c.kind, c.target);
  const service = provider && !["local", "server", "sqlite"].includes(provider.id) ? provider : null;
  const attempt = async (what: string, work: () => Promise<unknown>) => {
    setBusy(what); setError("");
    try { await work(); } catch (e) { setError(String(e)); } finally { setBusy(""); }
  };
  const note = (result: CheckUp | null, error: string) => { const found = { at: Date.now(), result, error }; health.set(c.id, found); setLast(found); setOpen(true); };
  const check = () => attempt("check", async () => {
    setOpen(false);
    try { note(await api.checkConnection(c.id), ""); } catch (e) { note(null, String(e)); }
  });
  const now = useNow();
  useEffect(() => { if (checks > 0) void check(); }, [checks]);
  const stale = !!last && now - last.at > STALE;
  const [state, dot] = busy === "check" ? ["Checking", "bg-soft/40"] : !last ? ["Not checked yet", "bg-soft/40"]
    : [`${last.error ? "Had a problem" : last.result?.problems.length ? "No previews" : "Ready"} ${ago(last.at, now)}`, stale ? "bg-soft/40" : last.error ? "bg-danger" : last.result?.problems.length ? "bg-change" : "bg-good"];
  const toggle = () => {
    setShown(!shown);
    if (!shown) void attempt("tables", async () => setTables(await api.schema(c.id)));
  };
  return (
    <li className="rounded-xl border border-line bg-raised">
      <div className="flex items-center gap-4 p-4">
        <span className="grid size-10 shrink-0 place-items-center rounded-lg bg-sunken"><Logo id={service?.id ?? c.kind} size={22} /></span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 font-medium"><span className="truncate">{c.name}</span><EnvironmentTag environment={c.shownAs} /><span className="truncate font-normal max-[1000px]:hidden text-soft">{service ? `${KINDS[c.kind].label} on ${service.name}` : KINDS[c.kind].label}</span></div>
          <div className="selectable truncate font-mono text-[13px] text-soft" title={place(c)}>{place(c)}</div>
        </div>
        <div className="grid shrink-0 grid-cols-[auto_auto] items-center justify-items-end gap-x-2.5 gap-y-2 text-soft">
          <span>Agents can read rows</span>
          <Toggle label={`Agents can read rows of ${c.name}`} on={c.allowReads} onChange={(on) => attempt("reads", async () => { await api.setAllowReads(c.id, on); onChange(); })} />
          {c.kind !== "mongodb" && <>
            <span>Agents can propose migrations</span>
            <Toggle label={`Agents can propose migrations for ${c.name}`} on={c.allowStructure} onChange={(on) => attempt("structure", async () => { await api.setAllowStructure(c.id, on); onChange(); })} />
          </>}
        </div>
      </div>
      {error && <div className="px-4 pb-4"><Notice tone="danger">{error}</Notice></div>}
      {open && last && <div className="px-4 pb-4">{last.result ? <CheckResult result={last.result} /> : <Notice tone="danger">{last.error}</Notice>}</div>}
      <div className="flex flex-wrap items-center gap-1 border-t border-line px-2 py-1.5 max-[1000px]:[&>button]:px-1.5">
        <Button look="quiet" className="h-8 px-2" aria-expanded={shown} onClick={toggle}>
          <ChevronRight size={16} className={`transition-transform ${shown ? "rotate-90" : ""}`} />
          {shown && tables ? plural(tables.length, c.kind === "mongodb" ? "collection" : "table") : c.kind === "mongodb" ? "Collections" : "Tables"}
        </Button>
        <Button look="quiet" className="h-8 px-2.5" busy={busy === "check"} onClick={check}><i className={`size-2 rounded-full ${dot}`} aria-hidden />Check<span className="font-normal max-[1000px]:sr-only">{state}</span></Button>
        <Backups connection={c} />
        <span className="flex-1" />
        <RulesSheet connection={c} onDone={onChange} />
        <DatabaseDialog providers={providers} unsupported={unsupported} old={c} onDone={() => { health.delete(c.id); setLast(undefined); setOpen(false); setTables(null); setShown(false); setError(""); onChange(); }}
          trigger={<Button look="quiet" className="h-8 px-2.5"><Pencil size={14} />Edit</Button>} />
        <Confirm title={`Remove ${c.name} from DBGuard?`} action="Remove"
          onConfirm={() => attempt("remove", async () => { await api.removeConnection(c.id); onChange(); })}
          trigger={<Button look="quiet" className="h-8 px-2.5"><Trash2 size={14} />Remove</Button>}>
          <p>The database itself is not touched. DBGuard forgets its password, and changes made there can no longer be undone from here.</p>
        </Confirm>
      </div>
      {shown && (
        <div className="border-t border-line p-4">
          {tables ? <Schema tables={tables} /> : busy === "tables" ? <p className="text-soft">Reading the structure</p> : <p className="text-soft">The structure could not be read.</p>}
          {tables && c.kind === "mongodb" && <Links connection={c} onChange={onChange} />}
        </div>
      )}
    </li>
  );
}

export function Databases({ connections, providers, unsupported, adding, onAdding, onChange }: {
  connections: Connection[]; providers: Provider[]; unsupported: Unsupported[]; adding: boolean; onAdding: (on: boolean) => void; onChange: () => void;
}) {
  const [checks, setChecks] = useState(0);
  return (
    <Page title="Databases" intro="Agents know these by name only. They never get the address or the password."
      action={<div className="flex gap-2">{connections.length > 1 && <Button onClick={() => setChecks(checks + 1)}>Check all</Button>}<DatabaseDialog shown={adding} onShown={onAdding} providers={providers} unsupported={unsupported} onDone={onChange} trigger={<Button look="solid"><Plus size={16} />Add database</Button>} /></div>}>
      {connections.length === 0 ? (
        <div className="rounded-xl border border-dashed border-soft/40 px-6 py-12 text-center">
          <p className="text-[16px] font-medium">No databases yet</p>
          <p className="mx-auto mt-1 max-w-sm text-soft">Add one, and agents can propose changes to it. Your data stays where it is.</p>
        </div>
      ) : (
        <ul className="space-y-3">{connections.map((c) => <Item key={c.id} connection={c} providers={providers} unsupported={unsupported} checks={checks} onChange={onChange} />)}</ul>
      )}
      <p className="mt-6 max-w-2xl text-soft">An agent that can open the database file, or that has the real password, can still skip DBGuard. Keep real passwords only here.</p>
    </Page>
  );
}
