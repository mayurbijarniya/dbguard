import { SlidersHorizontal } from "lucide-react";
import { useState } from "react";
import { api, type Connection, type Environment, type Rules } from "./api";
import { ENVIRONMENT } from "./format";
import { PROOF } from "./platform";
import { Button, field, Notice, Rows, Setting, Sheet, Toggle } from "./ui";

const readNames = (text: string) => text.split(/[\n,]/).map((n) => n.trim()).filter(Boolean);

function Form({ connection: c, onDone }: { connection: Connection; onDone: () => void }) {
  const [environment, setEnvironment] = useState<Environment | "">(c.environment ?? "");
  const [rules, setRules] = useState(c.rules);
  const [closed, setClosed] = useState(c.rules.closedTables.join(", "));
  const [hidden, setHidden] = useState(c.rules.hiddenColumns.join(", "));
  const [branches, setBranches] = useState(c.rules.branches.join(", "));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const set = (part: Partial<Rules>) => setRules({ ...rules, ...part });
  const toggle = (key: "hideSecrets" | "blockLoss" | "mustBackUp" | "askWho", label: string) => <Toggle label={label} on={rules[key]} onChange={(on) => set({ [key]: on })} />;
  const save = () => {
    setBusy(true); setError("");
    api.setRules(c.id, environment || null, { ...rules, closedTables: readNames(closed), hiddenColumns: readNames(hidden), branches: readNames(branches) })
      .then(onDone, (e) => setError(String(e))).finally(() => setBusy(false));
  };
  const number = `${field} w-28! text-right tabular-nums`;
  const table = c.kind === "mongodb" ? "collection" : "table";
  return (
    <>
      <div className="min-h-0 flex-1 space-y-6 overflow-y-auto px-6 pb-6">
        <Rows>
          <Setting title="What it is for" control={
            <select aria-label="What it is for" className={`${field} w-52!`} value={environment} onChange={(e) => setEnvironment(e.target.value as Environment | "")}>
              <option value="">{c.environment ? "Guess from its address" : `Guess (${ENVIRONMENT[c.shownAs].label.toLowerCase()})`}</option>
              {Object.entries(ENVIRONMENT).map(([key, { label }]) => <option key={key} value={key}>{label}</option>)}
            </select>
          }>Shown wherever a change waits for you.</Setting>
          <Setting title="Always ask who I am" control={toggle("askWho", "Always ask who I am")}>Needs {PROOF} here, even if that is off in Settings.</Setting>
        </Rows>
        <section>
          <h3 className="mb-2 font-medium">Changes</h3>
          <Rows>
            <Setting title="Most rows in one change" control={<input aria-label="Most rows in one change" type="number" min={1} className={number} placeholder="No limit" value={rules.maxRows ?? ""} onChange={(e) => set({ maxRows: e.target.value ? Math.max(1, Math.floor(Number(e.target.value))) : null })} />}>Larger changes are blocked, and you never see them as a question.</Setting>
            <Setting title={`Closed ${table}s`} control={<input aria-label={`Closed ${table}s`} className={`${field} w-64! font-mono text-[13px]`} placeholder={c.kind === "postgres" ? "payments, auth.*" : "payments, audit_log"} value={closed} onChange={(e) => setClosed(e.target.value)} />}>Agents can neither read nor change these.</Setting>
            {c.kind !== "mongodb" && <Setting title="Block migrations that delete data" control={toggle("blockLoss", "Block migrations that delete data")} />}
            {c.kind !== "mongodb" && <Setting title="Branches for its migrations" control={<input aria-label="Branches for its migrations" className={`${field} w-64! font-mono text-[13px]`} placeholder="main, master, production" value={branches} onChange={(e) => setBranches(e.target.value)} />}>On production, DBGuard warns about migrations from any other branch. release/* also works.</Setting>}
          </Rows>
        </section>
        {(c.canBackUp || rules.mustBackUp) && (
          <section>
            <h3 className="mb-2 font-medium">Backups</h3>
            <Rows>
              <Setting title="Insist on a backup before data is deleted" control={toggle("mustBackUp", "Insist on a backup before data is deleted")}>For deleted rows, columns and tables. “I have my own backup” is then not enough.</Setting>
              <Setting title="Make backups by itself" control={
                <select aria-label="Make backups by itself" className={`${field} w-40!`} value={rules.backUpDays ?? ""} onChange={(e) => set({ backUpDays: e.target.value ? Number(e.target.value) : null })}>
                  <option value="">Never</option><option value="1">Every day</option><option value="7">Every week</option><option value="30">Every 30 days</option>
                  {rules.backUpDays && ![1, 7, 30].includes(rules.backUpDays) && <option value={rules.backUpDays}>Every {rules.backUpDays} days</option>}
                </select>
              }>Only while DBGuard is open. A missed one is made soon after it opens.</Setting>
            </Rows>
          </section>
        )}
        <section>
          <h3 className="mb-2 font-medium">Reading</h3>
          <Rows>
            <Setting title="Hide columns that look like secrets" control={toggle("hideSecrets", "Hide columns that look like secrets")}>Such as password, token, api_key or ssn.</Setting>
            <Setting title="More private columns" control={<input aria-label="More private columns" className={`${field} w-64! font-mono text-[13px]`} placeholder="*email*, salary" value={hidden} onChange={(e) => setHidden(e.target.value)} />}>A star stands for any text, such as *email*. Agents see “hidden” instead of the value, and cannot search by it.</Setting>
            <Setting title="Rows agents can read in an hour" control={<input aria-label="Rows agents can read in an hour" type="number" min={0} className={number} value={rules.rowsPerHour} onChange={(e) => set({ rowsPerHour: Math.max(0, Math.floor(Number(e.target.value))) })} />}>At most 100 at once. Closing DBGuard does not reset the count.</Setting>
          </Rows>
        </section>
      </div>
      <div className="flex items-center gap-3 border-t border-line px-6 py-4">
        <div className="min-w-0 flex-1">{error && <Notice tone="danger">{error}</Notice>}</div>
        <Button look="solid" busy={busy} onClick={save}>Save limits</Button>
      </div>
    </>
  );
}

/** What agents may do with one database. */
export function RulesSheet({ connection, onDone }: { connection: Connection; onDone: () => void }) {
  const [shown, setShown] = useState(false);
  return (
    <Sheet title={`Limits for ${connection.name}`} shown={shown} onShown={setShown} trigger={<Button look="quiet" className="h-8 px-2.5"><SlidersHorizontal size={14} />Limits</Button>}>
      <Form connection={connection} onDone={() => { setShown(false); onDone(); }} />
    </Sheet>
  );
}
