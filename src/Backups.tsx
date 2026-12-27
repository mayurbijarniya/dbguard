import { COMPUTER } from "./platform";
import { save } from "@tauri-apps/plugin-dialog";
import { Archive, Download, FolderOpen, RotateCcw, Trash2 } from "lucide-react";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api, type Backup, type Connection } from "./api";
import { ago, plural, showSize } from "./format";
import { Button, Choice, Confirm, CopyBlock, Field, field, Notice, Rows, Sheet } from "./ui";

const ENDING: Partial<Record<Connection["kind"], string>> = { sqlite: "db", postgres: "dump", mysql: "sql", mariadb: "sql" };
const HOW: Partial<Record<Connection["kind"], string>> = { sqlite: "a normal SQLite file", postgres: "a file for pg_restore", mysql: "an SQL file", mariadb: "an SQL file" };
const SHORTEST = 12;
const date = (time: number) => new Date(time).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });

/** Without a passphrase, whoever finds the file can read everything in it. */
function Export({ connection: c, backup: b, onBack, onDone }: { connection: Connection; backup: Backup; onBack: () => void; onDone: (told: string) => void }) {
  const [way, setWay] = useState<"locked" | "plain">("locked");
  const [word, setWord] = useState("");
  const [again, setAgain] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const locked = way === "locked";
  const ready = !locked || (word.length >= SHORTEST && word === again);
  const send = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true); setError("");
    try {
      const name = `${c.name}-${new Date(b.createdAt).toISOString().slice(0, 10)}.${ENDING[c.kind] ?? "backup"}`;
      const to = await save({ title: "Save the backup", defaultPath: locked ? `${name}.enc` : name });
      if (!to) return;
      await api.exportBackup(b.id, to, locked ? word : null);
      onDone(locked ? "Saved with your passphrase. Without it, nobody can open the file, and DBGuard does not keep it." : `Saved as ${HOW[c.kind] ?? "a file"}. It is not encrypted, so keep it in a safe place.`);
    } catch (problem) { setError(String(problem)); } finally { setBusy(false); }
  };
  return (
    <form onSubmit={send} className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-6 pb-6">
        <p className="text-soft">The backup from {date(b.createdAt)}. A file outside this {COMPUTER} also helps if the {COMPUTER} is lost, because the backups here open only with its keychain.</p>
        <Choice label="Protection of the file" value={way} onChange={setWay} options={[{ value: "locked", label: "With a passphrase" }, { value: "plain", label: "Not encrypted" }]} />
        {locked ? (
          <>
            <div className="grid grid-cols-2 gap-3">
              <Field label="Passphrase" hint={`At least ${SHORTEST} characters`}><input className={field} type="password" autoComplete="new-password" required minLength={SHORTEST} value={word} onChange={(e) => setWord(e.target.value)} /></Field>
              <Field label="The same again" hint={again && word !== again ? <span className="text-danger">These are different</span> : undefined}><input className={field} type="password" autoComplete="new-password" required value={again} onChange={(e) => setAgain(e.target.value)} /></Field>
            </div>
            <div className="space-y-2 text-soft"><p>Keep the passphrase in a password manager, together with this command. It opens the file on any computer with openssl:</p><CopyBlock text={`openssl enc -d -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -in backup.enc -out backup.${ENDING[c.kind] ?? "file"}`} /></div>
          </>
        ) : <Notice tone="danger">Anybody who gets this file can read every row in it, also the columns that agents never see. Do not put it in a project folder or in a shared one.</Notice>}
        {error && <Notice tone="danger">{error}</Notice>}
      </div>
      <div className="flex justify-end gap-2 border-t border-line px-6 py-4">
        <Button onClick={onBack}>Back</Button>
        <Button type="submit" look={locked ? "solid" : "dangerSolid"} busy={busy} disabled={!ready}>{locked ? "Save" : "Save without encryption"}</Button>
      </div>
    </form>
  );
}

function List({ connection: c }: { connection: Connection }) {
  const [list, setList] = useState<Backup[] | null>(null);
  const [keep, setKeep] = useState(0);
  const [exporting, setExporting] = useState<Backup | null>(null);
  const [busy, setBusy] = useState("");
  const [told, setTold] = useState<{ text: string; bad?: boolean } | null>(null);
  const load = useCallback(() => {
    api.backups().then((all) => setList(all.filter((b) => b.connectionId === c.id || b.connectionName === c.name)), (e) => setTold({ text: String(e), bad: true }));
  }, [c]);
  useEffect(load, [load]);
  useEffect(() => { api.overview().then((o) => setKeep(o.settings.keepBackups), () => {}); }, []);
  const attempt = async (id: string, work: () => Promise<string>) => {
    setBusy(id); setTold(null);
    try { const text = await work(); if (text) setTold({ text }); } catch (e) { setTold({ text: String(e), bad: true }); } finally { setBusy(""); load(); }
  };
  const restore = (b: Backup) => attempt(b.id, async () => `Restored as ${await api.restoreBackup(b.id)}. ${c.name} itself was not touched.`);
  if (exporting) return <Export connection={c} backup={exporting} onBack={() => setExporting(null)} onDone={(text) => { setExporting(null); setTold({ text }); }} />;
  const now = Date.now();
  const onServer = c.kind === "sqlserver";
  return (
    <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-6 pb-6">
      <div className="flex items-center justify-between gap-6">
        <p className="text-soft">Each backup is restored once and compared with the database, before it is listed here. Restore makes a new database beside the real one. {onServer ? "The server keeps the files." : `They stay on this ${COMPUTER}, encrypted.`}{keep > 0 && ` The newest ${keep} are kept, and ${keep} from before changes.`} {c.rules.backUpDays ? `DBGuard makes one by itself ${c.rules.backUpDays === 1 ? "every day" : `every ${c.rules.backUpDays} days`} while it is open.` : "Under Limits, you can let DBGuard make them by itself."}</p>
        <Button look="solid" busy={busy === "new"} disabled={!!busy} onClick={() => attempt("new", async () => { await api.backUp(c.id); return "The backup is ready and was checked."; })}>Back up now</Button>
      </div>
      {!c.canRestore && <Notice>Supabase does not let DBGuard make a new database there. To restore, save the backup as a file and load it into a new project with pg_restore.</Notice>}
      {told && <Notice tone={told.bad ? "danger" : "good"}>{told.text}</Notice>}
      {list?.length === 0 && busy !== "new" && <p className="rounded-xl border border-dashed border-soft/40 px-6 py-8 text-center text-soft">No backups yet. DBGuard also makes one before a migration that cannot be undone.</p>}
      {!!list?.length && (
        <Rows>
          {list.map((b) => (
            <div key={b.id} className="flex items-center gap-2 px-4 py-3">
              <div className="min-w-0 flex-1">
                <div className="font-medium">{ago(b.createdAt, now)}{b.changeId && <span className="font-normal text-soft"> before a change</span>}</div>
                <div className="text-soft">{date(b.createdAt)}, {plural(b.made.tables, "table")}, {plural(b.made.rows, "row")}{b.size > 0 && `, ${showSize(b.size)}`}</div>
                <div className="text-[13px] break-words text-soft">{b.made.compared ? "Restored once, and every value was the same" : "Restored once, and the rows were counted"}{b.made.serverFile && <span className="selectable">. On the server as {b.made.serverFile}</span>}</div>
                {b.made.note && <div className="text-[13px] text-soft">{b.made.note}</div>}
              </div>
              {c.canRestore && <Button className="h-8 px-2.5" busy={busy === b.id} disabled={!!busy} onClick={() => restore(b)}><RotateCcw size={14} />Restore</Button>}
              {!b.made.serverFile && <Button look="quiet" className="size-8 px-0!" aria-label={`Save the backup from ${date(b.createdAt)} as a file`} title="Save as a file" disabled={!!busy} onClick={() => { setTold(null); setExporting(b); }}><Download size={16} /></Button>}
              <Confirm title={list.length === 1 ? "Delete the only backup?" : "Delete this backup?"} action="Delete" onConfirm={() => attempt(b.id, async () => { await api.removeBackup(b.id); return ""; })}
                trigger={<Button look="quiet" className="size-8 px-0!" aria-label={`Delete the backup from ${date(b.createdAt)}`} title="Delete" disabled={!!busy}><Trash2 size={16} /></Button>}>
                <p>{list.length === 1 && `DBGuard then has no backup of ${c.name} any more. `}{b.changeId && "It holds the data from before a change that may not be undoable. "}The data in it cannot be brought back afterwards. Your database is not touched.</p>
              </Confirm>
            </div>
          ))}
        </Rows>
      )}
      {!onServer && !!list?.length && <Button look="quiet" className="-ml-2 h-8 px-2" onClick={() => api.showFolder(true).catch((e) => setTold({ text: String(e), bad: true }))}><FolderOpen size={14} />Show where they are kept</Button>}
    </div>
  );
}

function why(c: Connection) {
  if (c.kind === "mongodb") return "DBGuard makes no backups of MongoDB, because every change it allows there can be undone. For everything else, use mongodump or the backups in Atlas.";
  if (c.target.service === "planetscale") return "PlanetScale makes backups by itself. You find them in its dashboard, under Backups.";
  return "Azure SQL makes backups by itself. To go back to an earlier time, open the database in the Azure portal and choose Restore.";
}

export function Backups({ connection: c }: { connection: Connection }) {
  const [shown, setShown] = useState(false);
  return (
    <Sheet title={`Backups of ${c.name}`} shown={shown} onShown={setShown} trigger={<Button look="quiet" className="h-8 px-2.5"><Archive size={14} />Backups</Button>}>
      {c.canBackUp ? <List connection={c} /> : <p className="px-6 pb-6 text-soft">{why(c)}</p>}
    </Sheet>
  );
}
