import { ArrowRight, ChevronLeft, ChevronRight, Fingerprint, KeyRound, LoaderCircle, Square, Undo2 } from "lucide-react";
import { AlertDialog } from "radix-ui";
import { motion } from "motion/react";
import { type ReactNode, useCallback, useEffect, useState } from "react";
import { AgentLogo } from "./logos";
import { api, type Backup, type ChangeView, type Connection, type RowChange, type RowPage, type TableView, type Value } from "./api";
import { approveLabel, details, type Fact, facts, needsName, plural, type Risk, risk, sameValue, showStatement, showValue, steps, timeLeft, told } from "./format";
import { Migration } from "./Migration";
import { Button, Choice, CopyBlock, EnvironmentTag, field, Notice, StatusTag } from "./ui";

const MARKS = 150;

function parts(t: TableView) {
  return [
    { n: t.deleted, word: "deleted", text: "text-danger", mark: "bg-danger" },
    { n: t.updated, word: "changed", text: "text-change", mark: "bg-change" },
    { n: t.inserted, word: "added", text: "text-accent", mark: "bg-accent" },
  ].filter((p) => p.n > 0);
}

/** One table and one mark for each affected row. */
function TableNode({ table, selected, onSelect }: { table: TableView; selected: boolean; onSelect: () => void }) {
  const kinds = parts(table);
  const total = kinds.reduce((n, k) => n + k.n, 0);
  const marks = kinds.flatMap((k) => Array<string>(Math.min(k.n, MARKS)).fill(k.mark)).slice(0, MARKS);
  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={onSelect}
      className={`w-full rounded-xl border bg-raised p-4 text-left transition-colors ${selected ? "border-ink" : "border-line hover:border-soft"}`}
    >
      <div className="flex items-baseline justify-between gap-3">
        <span className="truncate font-mono text-[14px] font-medium">{table.table}</span>
        <span className="flex shrink-0 gap-3">
          {kinds.map((k) => (
            <span key={k.word} className={k.text}>
              <b className="text-[22px] leading-none font-semibold tabular-nums">{k.n.toLocaleString("en-US")}</b> {k.word}
            </span>
          ))}
        </span>
      </div>
      <div className="mt-3 flex flex-wrap gap-[3px]" aria-hidden>
        {marks.map((mark, i) => (
          <i key={i} className={`h-2.5 w-1.5 rounded-[2px] ${mark}`} />
        ))}
      </div>
      {total > MARKS && <div className="mt-2 text-[13px] text-soft">First {MARKS} rows drawn</div>}
    </button>
  );
}

function ImpactMap({ tables, selected, onSelect }: { tables: TableView[]; selected: number; onSelect: (i: number) => void }) {
  const indexed = tables.map((table, i) => ({ table, i }));
  const direct = indexed.filter((t) => !t.table.linked);
  const linked = indexed.filter((t) => t.table.linked);
  const node = ({ table, i }: { table: TableView; i: number }) => (
    <TableNode key={table.table} table={table} selected={selected === i} onSelect={() => onSelect(i)} />
  );
  if (linked.length === 0) {
    return (
      <section>
        {direct.map(node)}
        <p className="mt-2 text-soft">No rows in other tables change.</p>
      </section>
    );
  }
  return (
    <section className="grid grid-cols-[minmax(0,1fr)_44px_minmax(0,1fr)] items-center">
      <div>
        <h2 className="mb-2 text-soft">Named in the statement</h2>
        {direct.map(node)}
      </div>
      <div className="flex h-full items-center self-stretch pt-7" aria-hidden>
        <div className="h-px flex-1 bg-soft/50" />
        <ArrowRight size={16} className="-ml-1.5 text-soft" />
      </div>
      <div>
        <h2 className="mb-2 text-soft">Also affected through links</h2>
        <div className="space-y-2.5">{linked.map(node)}</div>
      </div>
    </section>
  );
}

function Cell({ value, onApply }: { value: Value | undefined; onApply?: boolean }) {
  if (onApply) return <span className="text-soft italic">set when applied</span>;
  if (!value || value.type === "null") return <span className="text-soft italic">NULL</span>;
  return <>{showValue(value)}</>;
}

interface Column { name: string; i: number }

/** The old row on the left and the new one on the right. */
function SideLine({ row, table, columns }: { row: RowChange; table: TableView; columns: Column[] }) {
  const side = (values: Value[] | null, after: boolean) => columns.map(({ name, i }, n) => {
    const differs = !sameValue(row.before?.[i], row.after?.[i]);
    return (
      <td key={`${after} ${name}`} title={showValue(values?.[i])} className={`max-w-60 truncate px-3 py-1.5 font-mono text-[13px] ${after && n === 0 ? "border-l border-line" : ""} ${differs ? `font-medium ${after ? "bg-good-wash" : "bg-danger-wash"}` : "text-soft"}`}>
        <Cell value={values?.[i]} onApply={after && differs && table.setOnApply.includes(i)} />
      </td>
    );
  });
  return <tr className="border-t border-line">{side(row.before, false)}{side(row.after, true)}</tr>;
}

/** One line per side, like a diff: the old row, then the new one. */
function RowLine({ row, table, columns }: { row: RowChange; table: TableView; columns: Column[] }) {
  const both = !!row.before && !!row.after;
  const side = (values: Value[], added: boolean) => (
    <tr className={`${added && both ? "" : "border-t border-line"} ${added ? "bg-good-wash/45" : "bg-danger-wash/45"}`}>
      <td className={`w-7 pl-3 font-mono text-[13px] select-none ${added ? "text-good" : "text-danger"}`}>
        <span aria-hidden>{added ? "+" : "−"}</span><span className="sr-only">{both ? (added ? "After" : "Before") : added ? "Added" : "Deleted"}</span>
      </td>
      {columns.map(({ name, i }) => {
        const differs = both && !sameValue(row.before?.[i], row.after?.[i]);
        const onApply = added && table.setOnApply.includes(i) && (!both || differs);
        const tone = differs ? `font-medium ${added ? "bg-good-wash" : "bg-danger-wash"}` : both ? "text-soft" : "";
        return <td key={name} className={`max-w-72 truncate px-3 py-1.5 font-mono text-[13px] ${tone}`} title={showValue(values[i])}><Cell value={values[i]} onApply={onApply} /></td>;
      })}
    </tr>
  );
  return <>{row.before && side(row.before, false)}{row.after && side(row.after, true)}</>;
}

const KINDS = [["deleted", "Deleted"], ["updated", "Changed"], ["inserted", "Added"]] as const;
const SIDES = [["lines", "Lines"], ["sides", "Side by side"]] as const;

/** Every row can be reached, however many there are. */
function Rows({ id, index, table }: { id: string; index: number; table: TableView }) {
  const all = table.inserted + table.updated + table.deleted;
  const kinds = KINDS.filter(([kind]) => table[kind] > 0);
  const [kind, setKind] = useState<RowPage["kind"]>("");
  const [text, setText] = useState("");
  const [from, setFrom] = useState(0);
  const [found, setFound] = useState<{ total: number; rows: RowChange[] } | null>(null);
  const [error, setError] = useState("");
  const [layout, setLayout] = useState<"lines" | "sides">("lines");
  const [onlyChanged, setOnlyChanged] = useState(false);
  const first = !kind && !text.trim() && from === 0;
  useEffect(() => {
    setError("");
    if (first) { setFound(null); return; }
    let old = false;
    const timer = setTimeout(() => api.rows(id, { table: index, kind, text, from }).then((f) => { if (!old) setFound(f); }, (e) => { if (!old) setError(String(e)); }), text ? 200 : 0);
    return () => { old = true; clearTimeout(timer); };
  }, [id, index, kind, text, from, first]);
  const { total, rows } = (!first && found) || { total: all, rows: table.rows };
  const updates = kind === "updated" || kinds.every(([k]) => k === "updated");
  const columns = table.columns.map((name, i) => ({ name, i }))
    .filter(({ i }) => !updates || !onlyChanged || table.key.includes(i) || rows.some((r) => !sameValue(r.before?.[i], r.after?.[i])));
  const sides = updates && layout === "sides";
  const page = table.rows.length;
  const head = (prefix: string) => columns.map(({ name, i }, n) => (
    <th key={prefix + name} scope="col" className={`px-3 py-2 text-[13px] font-medium text-soft ${prefix === "after" && n === 0 ? "border-l border-line" : ""}`}>
      {table.key.includes(i) && <KeyRound size={12} className="mr-1.5 inline" aria-label="Primary key" />}{name}
    </th>
  ));
  return (
    <section>
      <div className="mb-2 flex flex-wrap items-center gap-x-3 gap-y-2">
        <h2 className="mr-auto font-medium">Rows in <span className="font-mono">{table.table}</span></h2>
        {updates && <Check on={onlyChanged} onChange={setOnlyChanged}>Only changed columns</Check>}
        {updates && <Choice label="Layout" value={layout} onChange={setLayout} options={SIDES.map(([value, label]) => ({ value, label }))} />}
        {kinds.length > 1 && <Choice label="Which rows" value={kind} onChange={(k) => { setKind(k); setFrom(0); }} options={[{ value: "", label: "All" }, ...kinds.map(([value, label]) => ({ value, label }))]} />}
        {all > 10 && <input type="search" aria-label="Find rows" className={`${field} w-44!`} placeholder="Find a value" value={text} onChange={(e) => { setText(e.target.value); setFrom(0); }} />}
      </div>
      {error && <Notice tone="danger">{error}</Notice>}
      <div className="max-h-96 overflow-auto rounded-xl border border-line bg-raised" tabIndex={0} role="region" aria-label={`Rows in ${table.table}`}>
        <table className="w-full border-collapse text-left whitespace-nowrap">
          <thead className="sticky top-0 bg-sunken">
            {sides && <tr><th scope="colgroup" colSpan={columns.length} className="px-3 pt-2 text-[13px] font-medium text-danger">Before</th><th scope="colgroup" colSpan={columns.length} className="border-l border-line px-3 pt-2 text-[13px] font-medium text-good">After</th></tr>}
            <tr>{!sides && <th className="w-7"><span className="sr-only">Side</span></th>}{head("")}{sides && head("after")}</tr>
          </thead>
          <tbody>{rows.map((row, i) => sides ? <SideLine key={from + i} row={row} table={table} columns={columns} /> : <RowLine key={from + i} row={row} table={table} columns={columns} />)}</tbody>
        </table>
        {total === 0 && <p className="px-4 py-6 text-center text-soft">No row matches.</p>}
      </div>
      {total > page && (
        <div className="mt-2 flex items-center justify-end gap-2 text-soft">
          <span role="status" className="tabular-nums">{(from + 1).toLocaleString("en-US")} to {(from + rows.length).toLocaleString("en-US")} of {plural(total, "row")}</span>
          <Button className="h-8 px-2" aria-label="Rows before" disabled={from === 0} onClick={() => setFrom(Math.max(0, from - page))}><ChevronLeft size={16} /></Button>
          <Button className="h-8 px-2" aria-label="More rows" disabled={from + rows.length >= total} onClick={() => setFrom(from + page)}><ChevronRight size={16} /></Button>
        </div>
      )}
    </section>
  );
}

const FACT = { danger: "text-danger", change: "text-change", good: "text-good" };

/** The answers that matter, before any detail. */
function Facts({ list }: { list: Fact[] }) {
  return (
    <dl className="grid grid-cols-4 divide-x divide-line rounded-xl border border-line bg-raised">
      {list.map((f) => (
        <div key={f.label} className="min-w-0 px-4 py-3">
          <dt className="text-[13px] text-soft">{f.label}</dt>
          <dd className={`mt-0.5 font-medium ${f.tone ? FACT[f.tone] : ""}`}>{f.value}</dd>
          {f.more && <dd className="text-[13px] leading-snug break-words text-soft">{f.more}</dd>}
        </div>
      ))}
    </dl>
  );
}

function useNow(active: boolean) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, [active]);
  return now;
}

function Check({ on, onChange, disabled, children }: { on: boolean; onChange: (on: boolean) => void; disabled?: boolean; children: ReactNode }) {
  return <label className="flex shrink-0 items-center gap-2 text-ink"><input type="checkbox" className="size-4 accent-accent" checked={on} disabled={disabled} onChange={(e) => onChange(e.target.checked)} />{children}</label>;
}

const RISK = { plain: "text-soft", change: "text-change", danger: "text-danger" };

function RiskLine({ risk: { label, tone, why } }: { risk: Risk }) {
  const reasons = why.length > 1 ? `${why.slice(0, -1).join(", ")} and ${why.at(-1)}` : why[0];
  return <p className="mb-3"><b className={`font-semibold ${RISK[tone]}`}>{label}</b><span className="text-soft">{reasons ? `, because ${reasons}.` : ". Nothing is deleted, and it can be undone."}</span></p>;
}

/** For the one kind of mistake that nothing can repair. */
function TypeName({ name, action, disabled, children, onDone }: { name: string; action: string; disabled: boolean; children: ReactNode; onDone: () => void }) {
  const [text, setText] = useState("");
  const [shown, setShown] = useState(false);
  const right = text.trim() === name.trim();
  const done = () => { setShown(false); onDone(); };
  return (
    <AlertDialog.Root open={shown} onOpenChange={(on) => { setShown(on); setText(""); }}>
      <AlertDialog.Trigger asChild><Button look="danger" disabled={disabled}>{children}</Button></AlertDialog.Trigger>
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-40 bg-black/40" />
        <AlertDialog.Content className="fixed top-1/2 left-1/2 z-50 w-[440px] max-w-[92vw] -translate-1/2 rounded-2xl border border-line bg-raised p-6 shadow-2xl">
          <AlertDialog.Title className="text-[17px] font-semibold tracking-tight">This deletes data on production for good</AlertDialog.Title>
          <AlertDialog.Description className="mt-2 text-soft">Undo cannot bring it back. Only a backup can, and only as a new database.</AlertDialog.Description>
          <form onSubmit={(e) => { e.preventDefault(); if (right) done(); }}>
            <label className="mt-4 block"><span className="selectable mb-1 block">Type <b className="font-semibold break-all">{name}</b> to go on</span><input autoFocus autoComplete="off" spellCheck={false} className={field} value={text} onChange={(e) => setText(e.target.value)} /></label>
            <div className="mt-6 flex justify-end gap-2">
              <AlertDialog.Cancel asChild><Button>Cancel</Button></AlertDialog.Cancel>
              <Button type="submit" look="dangerSolid" disabled={!right}>{action}</Button>
            </div>
          </form>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}

/** Approve reacts a moment after it appears, so a click meant for something
 *  else cannot land on it. */
const PAUSE = 900;

export function ChangeScreen({ id, version, askWho: always, connections, app }: { id: string; version: number; askWho: boolean; connections: Connection[]; /** The version of DBGuard. */ app: string }) {
  const [change, setChange] = useState<ChangeView | null>(null);
  const [selected, setSelected] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [settled, setSettled] = useState(false);
  const [backUp, setBackUp] = useState<boolean | null>(null);
  const [ownBackup, setOwnBackup] = useState(false);
  const [backups, setBackups] = useState<Backup[]>([]);
  const waiting = change?.status === "WAITING";
  const working = !!change && ["RECEIVED", "PREVIEWING", "APPLYING"].includes(change.status);
  const now = useNow(waiting || working);
  // Saving starts later than the change itself, so its time is taken here.
  const [since, setSince] = useState(0);
  const status = change?.status;
  useEffect(() => { if (status === "APPLYING") setSince(Date.now()); }, [status]);
  useEffect(() => {
    if (!waiting) return;
    setSettled(false);
    const timer = setTimeout(() => setSettled(true), PAUSE);
    return () => clearTimeout(timer);
  }, [waiting]);

  const load = useCallback(() => {
    api.change(id).then(setChange, (e) => setError(String(e)));
    api.backups().then(setBackups, () => {}); // only for the facts
  }, [id]);
  useEffect(load, [load, version]);

  const run = async (action: (id: string) => Promise<ChangeView>) => {
    setBusy(true);
    setError("");
    try {
      setChange(await action(id));
    } catch (e) {
      setError(String(e));
      load();
    } finally {
      setBusy(false);
    }
  };

  if (!change) return <div className="p-8 pt-14 text-soft">{error ? <Notice tone="danger">{error}</Notice> : "Loading"}</div>;

  const [first, ...others] = change.summary.split(/(?<=\.) /);
  const tense = (s: string) => told(s, change.status);
  const migration = change.migration;
  const deletes = change.tables.some((t) => t.deleted > 0) || !!migration?.lossy;
  const table = change.tables[selected];
  const connection = connections.find((c) => c.id === change.connectionId);
  const askWho = always || !!connection?.rules.askWho;
  const stoppable = change.status === "RECEIVED" || change.status === "PREVIEWING";
  // Undo covers the rest, so there a backup is only an offer.
  const risky = !!migration && !migration.undoable;
  const canBackUp = (risky || deletes) && !!connection?.canBackUp;
  const must = deletes && !!connection?.rules.mustBackUp;
  const making = must || (canBackUp && (backUp ?? risky));
  const missing = risky && deletes && !making && !ownBackup;
  const danger = risk(change, connection);
  const advice = steps(change);
  const started = change.status === "APPLYING" ? since : change.createdAt;
  const action = migration ? (migration.lossy ? "Approve and lose data" : "Approve migration") : approveLabel(change.tables);
  const approve = () => run((i) => api.approve(i, making));
  const showFooter = stoppable || waiting || change.canUndo || change.status === "UNKNOWN" || error;

  return (
    <div className="flex h-full flex-col">
      <div className="min-h-0 flex-1 overflow-y-auto">
        <motion.div key={id} initial={{ opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.18 }} className="mx-auto max-w-4xl space-y-8 px-8 pt-14 pb-10">
          <header>
            <div className="mb-3 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-soft">
              <StatusTag status={change.status} />
              <span className="inline-flex items-center gap-1.5"><AgentLogo name={change.agent} /><b className="font-medium text-ink">{change.agent}</b></span><span className="-ml-1">on <b className="font-medium text-ink">{change.connectionName}</b></span>
              {connection && <EnvironmentTag environment={connection.shownAs} />}
              <span>{new Date(change.createdAt).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })}</span>
            </div>
            <h1 aria-live="polite" className="selectable max-w-3xl text-[32px] leading-[1.15] font-semibold tracking-tight text-balance">
              {working ? (
                <span className="flex items-center gap-3"><LoaderCircle className="animate-spin text-accent" />{change.status !== "APPLYING" ? "Trying this on a copy" : change.message ? "Making a backup first" : "Saving to the real database"}{started > 0 && now - started > 2000 && <span className="text-[19px] font-normal text-soft tabular-nums" aria-hidden>{timeLeft(now, started)}</span>}</span>
              ) : first ? tense(first) : "This change was not previewed."}
            </h1>
            {others.length > 0 && (
              <p className={`selectable mt-2 max-w-3xl text-[19px] leading-snug ${deletes && others.some((o) => o.includes("deleted")) ? "text-danger" : "text-change"}`}>{others.map(tense).join(" ")}</p>
            )}
            {change.reason && <p className="selectable mt-3 max-w-2xl text-soft">The agent's reason: “{change.reason}”</p>}
          </header>

          {(change.tables.length > 0 || migration) && <div>{waiting && <RiskLine risk={danger} />}<Facts list={facts(change, connection, backups, making)} /></div>}
          {change.message && !working && <Notice tone={["FAILED", "UNKNOWN", "PARTLY", "UNVERIFIED"].includes(change.status) ? "danger" : "change"}>{change.message}</Notice>}
          {advice.length > 0 && (
            <section>
              <h2 className="mb-2 font-medium">What to do now</h2>
              <ol className="selectable max-w-2xl list-decimal space-y-1 pl-5">{advice.map((a) => <li key={a}>{a}</li>)}</ol>
              <details className="mt-3 text-soft">
                <summary>Details for a bug report</summary>
                <p className="mt-2 mb-2">Without the statement, the rows and quoted names. Read it before you send it.</p>
                <CopyBlock text={details(change, connection, app)} />
              </details>
            </section>
          )}
          {change.tables.length > 0 && <ImpactMap tables={change.tables} selected={selected} onSelect={setSelected} />}
          {change.impacts.length > 0 && (
            <section>
              <h2 className="mb-2 font-medium">Links that will lead nowhere</h2>
              <ul className="selectable space-y-1.5 text-danger">{change.impacts.map((i) => <li key={i}>{tense(i)}</li>)}</ul>
            </section>
          )}
          {change.note && <Notice tone={migration ? "change" : "plain"}>{change.note}</Notice>}
          {table && <Rows key={`${id} ${table.table}`} id={id} index={selected} table={table} />}
          {migration && <Migration migration={migration} waiting={waiting} />}

          <section>
            <h2 className="mb-2 font-medium">{migration ? (migration.files.length ? "Files" : "Script") : "Statement"}</h2>
            <pre tabIndex={0} className="max-h-96 overflow-auto rounded-xl border border-line bg-sunken p-4 font-mono text-[13px] whitespace-pre-wrap">{showStatement(change.statement)}</pre>
          </section>
        </motion.div>
      </div>

      {showFooter && (
        <footer className="border-t border-line bg-raised py-3.5">
          <div className="mx-auto flex max-w-4xl flex-wrap items-center justify-end gap-3 px-8">
            <div className="min-w-40 flex-1 text-soft" role="status">
              {error ? <span className="selectable text-danger">{error}</span>
                : stoppable ? "The real database is not touched. A large one can take a few minutes."
                : waiting && change.expiresAt ? <><span className="max-[1000px]:hidden">The real database has not changed. </span>Expires in <span className="tabular-nums">{timeLeft(change.expiresAt, now)}</span></>
                : change.status === "UNKNOWN" ? "The connection dropped while saving. DBGuard will not retry by itself."
                : change.canUndo && migration ? "Undo takes the additions away again, as long as nobody uses them."
                : change.canUndo ? "Undo puts the original rows back, unless they changed since." : null}
            </div>
            {stoppable && <Button disabled={busy} onClick={() => { setBusy(true); api.stopPreview(id).then(load, (e) => setError(String(e))).finally(() => setBusy(false)); }}><Square size={14} />Stop</Button>}
            {waiting && (
              <>
                {canBackUp && <Check on={making} disabled={must || busy} onChange={setBackUp}>Back up first</Check>}
                {risky && deletes && !making && <Check on={ownBackup} disabled={busy} onChange={setOwnBackup}>I have my own backup</Check>}
                {needsName(change, connection)
                  ? <TypeName name={change.connectionName} action={action} disabled={busy || !settled || missing} onDone={approve}>{askWho && <Fingerprint size={16} />}{action}</TypeName>
                  : <Button look={deletes ? "danger" : "plain"} disabled={busy || !settled || missing} onClick={approve}>{askWho && <Fingerprint size={16} />}{action}</Button>}
                <Button look="solid" className="px-6" disabled={busy} onClick={() => run(api.reject)}>Reject</Button>
              </>
            )}
            {change.canUndo && <Button disabled={busy} onClick={() => run(api.undo)}>{askWho ? <Fingerprint size={16} /> : <Undo2 size={16} />}Undo</Button>}
            {change.status === "UNKNOWN" && <Button look="solid" disabled={busy} onClick={() => run(api.resolveUnknown)}>{migration ? "Check the real structure" : "Check the real rows"}</Button>}
          </div>
        </footer>
      )}
    </div>
  );
}
