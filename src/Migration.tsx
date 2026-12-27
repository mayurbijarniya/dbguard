import { ArrowRight, Minus, PencilLine, Plus, TriangleAlert } from "lucide-react";
import type { MigrationView, StructureChange } from "./api";
import { plural } from "./format";
import { Notice } from "./ui";

const LOOKS = {
  removed: { icon: Minus, text: "text-danger", title: "Removed" },
  added: { icon: Plus, text: "text-accent", title: "Added" },
  changed: { icon: PencilLine, text: "text-change", title: "Changed" },
  renamed: { icon: PencilLine, text: "text-change", title: "Renamed" },
} as const;

/** Tables in the order in which they matter: what loses something comes first. */
function byTable(changes: StructureChange[]) {
  const groups = Map.groupBy(changes, (c) => (c.kind === "table" ? c.name : c.table));
  const weight = (list: StructureChange[]) => (list.some((c) => c.action === "removed") ? 0 : 1);
  return [...groups].sort(([, a], [, b]) => weight(a) - weight(b));
}

function Line({ change: c, loss }: { change: StructureChange; loss?: string }) {
  const { icon: Icon, text, title } = LOOKS[c.action];
  const whole = c.kind === "table";
  return (
    <li className="flex gap-3 px-4 py-2.5">
      <Icon size={16} className={`mt-0.5 shrink-0 ${text}`} aria-label={title} />
      <div className="min-w-0 flex-1">
        <div>
          <span className={text}>{title} {c.kind}</span>{" "}
          {c.action === "renamed"
            ? <span className="font-mono text-[13px]">{c.before} <ArrowRight size={12} className="inline text-soft" aria-label="to" /> {c.after}</span>
            : c.name !== c.kind && <span className="font-mono text-[13px]">{c.name}</span>}
          {loss && <b className="ml-2 font-medium text-danger">{loss}</b>}
        </div>
        {c.action === "changed" && (
          <div className="mt-0.5 font-mono text-[13px] break-words">
            <span className="text-soft line-through">{c.before || "nothing"}</span> <span>{c.after || "nothing"}</span>
          </div>
        )}
        {(c.action === "added" || c.action === "removed") && !whole && (c.after || c.before) && (
          <div className="mt-0.5 font-mono text-[13px] break-words text-soft">{c.after || c.before}</div>
        )}
        {whole && c.parts.length > 0 && (
          <ul className="mt-1 space-y-0.5 font-mono text-[13px] break-words text-soft">{c.parts.map((p) => <li key={p}>{p}</li>)}</ul>
        )}
      </div>
    </li>
  );
}

/** The structure before and after, as measured on the copy. */
export function Migration({ migration: m, waiting }: { migration: MigrationView; waiting: boolean }) {
  const lossOf = (c: StructureChange) => {
    const found = m.lost.find((l) => (c.kind === "table" ? l.kind === "rows" && l.table === (c.before || c.name) : c.kind === "column" && l.table === c.table && l.column === c.name && l.kind !== "rows"));
    if (!found || (c.kind === "table" && c.action !== "removed")) return;
    return found.kind === "rows" ? plural(found.count, "row") : found.kind === "values" ? plural(found.count, "value") : `${plural(found.count, "value")} converted`;
  };
  const rows = m.steps.filter((s) => s.rows !== null);
  return (
    <>
      {waiting && m.lossy && (
        <Notice tone="danger">
          <b className="flex items-center gap-2 font-medium"><TriangleAlert size={16} aria-hidden />This data cannot be brought back by DBGuard</b>
          <p className="mt-1">After this, only a backup still has it. Approve only if the data is really no longer needed.</p>
        </Notice>
      )}
      {waiting && m.step_by_step && m.steps.length > 1 && (
        <Notice tone="change">MySQL and MariaDB save every step right away. All steps worked on the copy, but if one fails on the real database, the earlier ones stay.</Notice>
      )}
      {m.changes.length > 0 && (
        <section>
          <h2 className="mb-2 font-medium">Structure</h2>
          <div className="space-y-3">
            {byTable(m.changes).map(([table, changes]) => (
              <div key={table} className="selectable overflow-hidden rounded-xl border border-line bg-raised">
                <h3 className="truncate border-b border-line bg-sunken px-4 py-2 font-mono text-[13px] font-medium">{table || "Outside of tables"}</h3>
                <ul className="divide-y divide-line">{changes.map((c) => <Line key={`${c.action} ${c.kind} ${c.name}`} change={c} loss={lossOf(c)} />)}</ul>
              </div>
            ))}
          </div>
        </section>
      )}
      {rows.length > 0 && (
        <section>
          <h2 className="mb-2 font-medium">Rows that the script writes</h2>
          <ul className="selectable divide-y divide-line overflow-hidden rounded-xl border border-line bg-raised">
            {rows.map((s, i) => (
              <li key={i} className="flex items-baseline justify-between gap-4 px-4 py-2.5">
                <code className="min-w-0 truncate font-mono text-[13px]" title={s.sql}>{s.sql.replace(/\s+/g, " ")}</code>
                <span className="shrink-0 text-change tabular-nums">{plural(s.rows ?? 0, "row")}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {waiting && !m.lossy && <p className="text-soft">{m.undoable ? "You can undo this afterwards, as long as nobody uses the new parts. The undo was tried on the copy." : m.no_undo}</p>}
    </>
  );
}
