import { open } from "@tauri-apps/plugin-dialog";
import { ArrowLeft, CircleCheck, ExternalLink, FolderOpen, Search, TriangleAlert, X } from "lucide-react";
import { Dialog } from "radix-ui";
import { type FormEvent, type ReactNode, useRef, useState } from "react";
import { api, type Auth, type CheckUp, type Connection, type Gateway, type Kind, type Problem, type Provider, type Target, type Unsupported } from "./api";
import { isExposed } from "./format";
import { KINDS, Logo, providerOf } from "./logos";
import { Button, Choice, CopyBlock, Field, field, Notice } from "./ui";

const GROUPS = [
  { id: "local", label: "Yours" },
  { id: "cloud", label: "Big clouds" },
  { id: "hosted", label: "Database services" },
] as const;
const LOGINS: Record<Auth, string> = { password: "Password", aws: "AWS IAM", google: "Google IAM", azure: "Microsoft Entra" };
const WAYS: Record<Gateway, string> = { ssh: "SSH", aws: "Session Manager", google: "Google's proxy" };
const mono = `${field} font-mono text-[13px]`;

function Picker({ providers, unsupported, onPick }: { providers: Provider[]; unsupported: Unsupported[]; onPick: (p: Provider) => void }) {
  const [text, setText] = useState("");
  const wanted = text.trim().toLowerCase();
  const match = (p: Provider) => [p.name, p.note, ...p.kinds.map((k) => KINDS[k].label)].some((t) => t.toLowerCase().includes(wanted));
  const found = providers.filter(match);
  const others = wanted ? unsupported.filter((u) => u.name.toLowerCase().includes(wanted)) : [];
  return (
    <>
      <div className="flex shrink-0 items-center justify-between px-6 pt-6">
        <Dialog.Title className="text-[20px] font-semibold tracking-tight">Where is your database?</Dialog.Title>
        <Dialog.Close asChild><Button look="quiet" className="-mr-2 size-8 px-0!" aria-label="Close"><X size={18} /></Button></Dialog.Close>
      </div>
      <div className="relative mx-6 mt-4 shrink-0">
        <Search size={16} className="absolute top-2.5 left-3 text-soft" aria-hidden />
        <input className={`${field} pl-9`} autoFocus value={text} onChange={(e) => setText(e.target.value)} placeholder="Search, such as Supabase or MySQL" aria-label="Search"
          onKeyDown={(e) => { if (e.key === "Enter" && found.length === 1) { e.preventDefault(); onPick(found[0]!); } }} />
      </div>
      <div className="mt-1 min-h-72 space-y-5 overflow-y-auto px-6 pt-4 pb-6">
        {GROUPS.map((g) => {
          const list = found.filter((p) => p.group === g.id);
          return list.length > 0 && (
            <section key={g.id}>
              <h3 className="mb-2 text-[13px] text-soft">{g.label}</h3>
              <div className="grid grid-cols-3 gap-2">
                {list.map((p) => (
                  <button key={p.id} type="button" onClick={() => onPick(p)} className="flex h-12 items-center gap-3 rounded-lg border border-line px-3 text-left font-medium hover:border-soft hover:bg-sunken">
                    <Logo id={p.id} /><span className="min-w-0 leading-tight">{p.name}</span>
                  </button>
                ))}
              </div>
            </section>
          );
        })}
        {others.map((u) => <Notice key={u.name} tone="change"><b className="font-medium">{u.name} does not work with DBGuard.</b> {u.why}</Notice>)}
        {found.length === 0 && others.length === 0 && (
          <p className="text-soft">Nothing with this name. If it is a PostgreSQL, MySQL, MariaDB, MongoDB or SQL Server database, choose <button type="button" className="font-medium text-accent" onClick={() => setText("Another server")}>Another server</button>.</p>
        )}
      </div>
    </>
  );
}

function Problems({ problems }: { problems: Problem[] }) {
  return (
    <div className="space-y-3">
      {problems.map((p) => (
        <Notice key={p.text} tone="change">
          <p>{p.text}</p>
          {p.command && <div className="mt-2"><p className="mb-1.5">Run this in the Terminal, then check again:</p><CopyBlock text={p.command} /></div>}
        </Notice>
      ))}
    </div>
  );
}

/** Connected, but can a preview be made? Checked right away, not at the first change. */
export function CheckResult({ result }: { result: CheckUp }) {
  const ready = result.problems.length === 0;
  return (
    <div className="space-y-3">
      <p className={`flex items-center gap-2 font-medium ${ready ? "text-good" : "text-change"}`}>
        {ready ? <CircleCheck size={16} /> : <TriangleAlert size={16} />}
        {ready ? `Connected to ${result.version}. Previews are ready.` : `Connected to ${result.version}, but previews cannot be made yet.`}
      </p>
      {!ready && <Problems problems={result.problems} />}
    </div>
  );
}

function FileField({ label, hint, value, onChange }: { label: string; hint?: ReactNode; value: string; onChange: (path: string) => void }) {
  const pick = async () => {
    const path = await open({ title: label, multiple: false });
    if (path) onChange(path);
  };
  return (
    <Field label={label} hint={hint}>
      <div className="flex gap-2">
        <input className={mono} value={value} onChange={(e) => onChange(e.target.value)} />
        <Button onClick={pick}><FolderOpen size={16} />Choose</Button>
      </div>
    </Field>
  );
}

const blank = (p: Provider, kind: Kind): Target => ({
  host: p.id === "local" ? "localhost" : "", port: KINDS[kind].port, database: "", user: "", path: "",
  tls: p.id !== "local", service: p.service === "planetscale" && kind !== "mysql" ? "none" : p.service,
  srv: kind === "mongodb" && ["atlas", "azuremongo"].includes(p.id), auth: "password",
  ssh: "", awsInstance: "", googleInstance: "", awsProfile: "", caFile: "", caOnly: false, clientCert: "", clientKey: "",
  project: "", authSource: "", privateIp: false, links: [],
});
const wayOf = (t: Target): Gateway | "direct" => (t.ssh ? "ssh" : t.awsInstance ? "aws" : t.googleInstance ? "google" : "direct");

function Form({ providers, provider, old, start, onProvider, onBack, onSaved }: {
  providers: Provider[]; provider: Provider; old?: Connection; start?: { kind: Kind; target: Target; password: string | null };
  onProvider: (p: Provider, start: { kind: Kind; target: Target; password: string | null }) => void;
  onBack?: () => void; onSaved: (c: Connection) => void;
}) {
  const [kind, setKind] = useState<Kind>(old?.kind ?? start?.kind ?? provider.kinds[0]!);
  const [target, setTarget] = useState<Target>(old?.target ?? start?.target ?? blank(provider, kind));
  const [way, setWay] = useState<Gateway | "direct">(old ? wayOf(old.target) : provider.id === "alloydb" ? "google" : "direct");
  const [name, setName] = useState(old?.name ?? start?.target.database ?? "");
  const [password, setPassword] = useState(start?.password ?? "");
  const [token, setToken] = useState("");
  const [address, setAddress] = useState("");
  const [note, setNote] = useState(start ? `The address was read. This is ${provider.name}.` : "");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const form = useRef<HTMLFormElement>(null);
  const set = (part: Target) => setTarget((t) => ({ ...t, ...part }));

  const readAddress = async (text: string) => {
    setError("");
    try {
      const read = await api.readAddress(text);
      const found = providers.find((p) => p.id === read.provider)
        ?? (provider.hosts.length === 0 && provider.kinds.includes(read.kind) ? provider : providerOf(providers, read.kind, read.target))!;
      const target = { ...blank(found, read.kind), ...read.target };
      setAddress("");
      if (found.id !== provider.id) return onProvider(found, { kind: read.kind, target, password: read.password });
      setKind(read.kind); setTarget(target); setPassword(read.password ?? "");
      setName((n) => n || read.target.database);
      setNote("The address was read. Check the fields below.");
    } catch (problem) {
      setError(String(problem));
    }
  };
  const chooseKind = (next: Kind) => { setKind(next); setTarget(blank(provider, next)); setNote(""); };
  const chooseWay = (next: Gateway | "direct") => { setWay(next); set({ ssh: "", awsInstance: "", googleInstance: "", privateIp: false }); };
  const pickDatabase = async () => {
    const path = await open({ title: "Choose a SQLite file", multiple: false });
    if (!path) return;
    set({ path });
    setName((n) => n || (path.split(/[\\/]/).pop() ?? "").replace(/\.\w+$/, ""));
  };
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true); setError(""); setNote("");
    // A typed port that was emptied means the usual one.
    const ready = { ...target, port: target.port || KINDS[kind].port };
    const login = { password: password || null, token: token || null };
    try {
      onSaved(old ? await api.updateConnection(old.id, name, ready, login) : await api.addConnection(name, kind, ready, login));
    } catch (problem) {
      setError(String(problem));
      setBusy(false);
      requestAnimationFrame(() => form.current?.querySelector("[role=alert]")?.scrollIntoView({ block: "nearest" }));
    }
  };

  const online = kind !== "sqlite";
  const usesHost = way !== "google";
  const byPassword = (target.auth ?? "password") === "password";
  const ownFile = provider.certificate === "file" || provider.certificate === "fileonly";
  const general = provider.id === "server" || provider.id === "local";
  const waysHere = provider.gateways.filter((g) => !target.srv || g === "google");

  return (
    <form ref={form} onSubmit={submit} className="flex min-h-0 flex-col">
      <div className="min-h-0 overflow-y-auto p-6">
      <div className="flex items-center gap-3">
        {onBack && <Button look="quiet" className="-ml-2 size-8 px-0!" aria-label="Back to the list" onClick={onBack}><ArrowLeft size={18} /></Button>}
        <Logo id={provider.id} size={22} />
        <Dialog.Title className="text-[20px] font-semibold tracking-tight">{old ? `Edit ${old.name}` : provider.name}</Dialog.Title>
      </div>

      <div className="mt-5 space-y-4">
        {!old && provider.kinds.length > 1 && (
          <Choice label="Database type" value={kind} onChange={chooseKind} options={provider.kinds.map((k) => ({ value: k, label: KINDS[k].label }))} />
        )}

        {provider.steps.length > 0 && !old && (
          <details className="rounded-lg bg-sunken px-3.5 py-2.5" open={!general}>
            <summary className="font-medium">Where to find the address</summary>
            <ol className="mt-2 list-decimal space-y-1 pl-5 text-soft">{provider.steps.map((s) => <li key={s}>{s}</li>)}</ol>
            {provider.docs && <Button look="quiet" className="mt-1.5 -ml-2 h-8 px-2" onClick={() => api.openDocs(provider.id).catch((e) => setError(String(e)))}>Open the documentation<ExternalLink size={14} /></Button>}
          </details>
        )}

        {!online ? (
          <Field label="Database file">
            <div className="flex gap-2">
              <input className={mono} required value={target.path ?? ""} onChange={(e) => set({ path: e.target.value })} placeholder="/path/to/shop.db" />
              <Button onClick={pickDatabase}><FolderOpen size={16} />Choose</Button>
            </div>
          </Field>
        ) : (
          <>
            {!old && usesHost && (
              <Field label="Paste the address, or fill in the fields">
                <div className="flex gap-2">
                  <input className={mono} type="password" autoComplete="off" value={address} placeholder={provider.example} onChange={(e) => setAddress(e.target.value)}
                    onPaste={(e) => { const text = e.clipboardData.getData("text"); if (text.includes("://")) { e.preventDefault(); void readAddress(text); } }}
                    onKeyDown={(e) => { if (e.key === "Enter" && address) { e.preventDefault(); void readAddress(address); } }} />
                  <Button disabled={!address} onClick={() => readAddress(address)}>Fill in</Button>
                </div>
              </Field>
            )}
            {note && <p role="status" className="flex items-center gap-2 text-good"><CircleCheck size={16} />{note}</p>}

            {waysHere.length > 0 && (
              <div>
                <span className="mb-1.5 block text-soft">Connection</span>
                <Choice label="Connection" value={way} onChange={chooseWay} options={[{ value: "direct", label: "Direct" }, ...waysHere.map((g) => ({ value: g, label: WAYS[g] }))]} />
              </div>
            )}
            {way === "ssh" && <Field label="SSH server" hint="DBGuard uses your own SSH keys. It must already work in the Terminal without a password."><input className={field} required value={target.ssh ?? ""} onChange={(e) => set({ ssh: e.target.value.trim() })} placeholder="me@example.com" /></Field>}
            {way === "aws" && <Field label="EC2 instance in the same network" hint="Needs the aws command and its Session Manager plugin, signed in to your account."><input className={field} required value={target.awsInstance ?? ""} onChange={(e) => set({ awsInstance: e.target.value.trim() })} placeholder="i-0123456789abcdef0" /></Field>}
            {way === "google" && (
              <>
                <Field label={provider.id === "alloydb" ? "Instance URI" : "Connection name"} hint={provider.id === "alloydb" ? "Needs alloydb-auth-proxy, signed in with gcloud." : "Needs cloud-sql-proxy, signed in with gcloud auth application-default login."}>
                  <input className={mono} required value={target.googleInstance ?? ""} onChange={(e) => set({ googleInstance: e.target.value.trim() })} placeholder={provider.id === "alloydb" ? provider.example : "my-project:us-central1:shop"} />
                </Field>
                <label className="flex items-center gap-2.5"><input type="checkbox" className="size-4 accent-(--c-accent-solid)" checked={!!target.privateIp} onChange={(e) => set({ privateIp: e.target.checked })} />The instance has only a private address</label>
              </>
            )}

            {usesHost && (
              <div className={target.srv ? "" : "grid grid-cols-[minmax(0,1fr)_96px] gap-3"}>
                <Field label="Host"><input className={field} required value={target.host ?? ""} onChange={(e) => set({ host: e.target.value.trim() })} /></Field>
                {!target.srv && <Field label="Port"><input className={field} inputMode="numeric" value={target.port || ""} placeholder={String(KINDS[kind].port)} onChange={(e) => set({ port: Math.min(65535, Number(e.target.value.replace(/\D/g, ""))) })} /></Field>}
              </div>
            )}
            <Field label="Database"><input className={field} required value={target.database ?? ""} onChange={(e) => set({ database: e.target.value })} /></Field>

            {provider.logins.length > 1 && (
              <div>
                <span className="mb-1.5 block text-soft">Login</span>
                <Choice label="Login" value={target.auth ?? "password"} onChange={(auth) => { set({ auth }); setPassword(""); }}
                  options={provider.logins.filter((l) => l !== "google" || kind !== "sqlserver").filter((l) => l !== "aws" || kind !== "sqlserver").map((l) => ({ value: l, label: LOGINS[l] }))} />
              </div>
            )}
            <div className={byPassword ? "grid grid-cols-2 gap-3" : ""}>
              <Field label="Username"><input className={field} required={kind !== "mongodb"} autoComplete="off" value={target.user ?? ""} onChange={(e) => set({ user: e.target.value })} /></Field>
              {byPassword && <Field label="Password"><input className={field} type="password" autoComplete="off" value={password} onChange={(e) => setPassword(e.target.value)} placeholder={old ? "Leave empty to keep it" : ""} /></Field>}
            </div>
            {!byPassword && <p className="text-soft">DBGuard asks your {target.auth === "aws" ? "aws" : target.auth === "google" ? "gcloud" : "az"} command for a login that works for a few minutes. Nothing is saved.</p>}
            {(target.auth === "aws" || way === "aws") && <Field label="AWS profile (optional)"><input className={field} value={target.awsProfile ?? ""} onChange={(e) => set({ awsProfile: e.target.value })} placeholder="default" /></Field>}

            {target.service === "neon" && (
              <>
                <Field label="Neon API key" hint="Used only to make and delete preview branches. It stays in your keychain."><input className={field} required={!old} type="password" autoComplete="off" value={token} onChange={(e) => setToken(e.target.value)} placeholder={old ? "Leave empty to keep it" : ""} /></Field>
                <Field label="Project ID (optional)" hint="Only needed if DBGuard cannot find the project by itself, such as with a key for one project."><input className={field} value={target.project ?? ""} onChange={(e) => set({ project: e.target.value.trim() })} /></Field>
              </>
            )}
            {target.service === "planetscale" && (
              <div className="grid grid-cols-2 gap-3">
                <Field label="Organization/branch"><input className={field} required value={target.project ?? ""} onChange={(e) => set({ project: e.target.value.trim() })} placeholder="acme/main" /></Field>
                <Field label="Service token (ID:TOKEN)"><input className={field} required={!old} type="password" autoComplete="off" value={token} onChange={(e) => setToken(e.target.value)} placeholder={old ? "Leave empty to keep it" : ""} /></Field>
              </div>
            )}

            {ownFile && usesHost && (
              <FileField label="Certificate file" value={target.caFile ?? ""} onChange={(caFile) => set({ caFile, caOnly: provider.certificate === "fileonly" && !!caFile })}
                hint={`${provider.name} signs its own certificates. Without this file, DBGuard cannot know that it is talking to the real server.`} />
            )}

            {(general || kind === "mongodb" || ownFile) && usesHost && (
              <details className="rounded-lg border border-line px-3.5 py-2.5" open={!!(old && (target.clientCert || target.authSource || (general && target.caFile)))}>
                <summary className="text-soft">More options</summary>
                <div className="space-y-4 pt-3 pb-1">
                  {general && !target.srv && <label className="flex items-center gap-2.5"><input type="checkbox" className="size-4 accent-(--c-accent-solid)" checked={!!target.tls} onChange={(e) => set({ tls: e.target.checked })} />Encrypt the connection, and check the server's certificate</label>}
                  {general && target.tls && <FileField label="Certificate file to trust" value={target.caFile ?? ""} onChange={(caFile) => set({ caFile, ...(caFile ? {} : { caOnly: false }) })} />}
                  {target.caFile && <label className="flex items-start gap-2.5"><input type="checkbox" className="mt-1 size-4 accent-(--c-accent-solid)" checked={!!target.caOnly} onChange={(e) => set({ caOnly: e.target.checked })} /><span>The certificate names no server<span className="block text-[13px] text-soft">Trust only this file, and do not compare the server's name with it.</span></span></label>}
                  {target.tls && <FileField label="Client certificate" value={target.clientCert ?? ""} onChange={(clientCert) => set({ clientCert })} />}
                  {target.tls && target.clientCert && <FileField label="Client key" value={target.clientKey ?? ""} onChange={(clientKey) => set({ clientKey })} />}
                  {kind === "mongodb" && <Field label="Database that holds the user"><input className={field} value={target.authSource ?? ""} onChange={(e) => set({ authSource: e.target.value.trim() })} placeholder="admin" /></Field>}
                </div>
              </details>
            )}
          </>
        )}

        {online && way === "direct" && isExposed(target) && target.host && (
          <Notice tone="danger">
            <p>This connection is not encrypted. Others on the network can read the rows and the login.</p>
            <Button className="mt-2 h-8 px-2.5" onClick={() => set({ tls: true })}>Encrypt the connection</Button>
          </Notice>
        )}
        {kind === "sqlserver" && general && <Notice>The preview copy is made on the server itself, so this user must be allowed to back up and create databases.</Notice>}
        {provider.note && <Notice tone={provider.note.includes("do not work") || provider.note.includes("bills") || provider.note.includes("cannot be previewed") ? "change" : "plain"}>{provider.note}</Notice>}
        <Field label="Name that agents will see"><input className={field} required maxLength={60} value={name} onChange={(e) => setName(e.target.value)} placeholder="shop" /></Field>
      </div>
      </div>

      {error && <div role="alert" className="max-h-40 shrink-0 overflow-y-auto border-t border-line px-6 pt-4"><Notice tone="danger">{error}</Notice></div>}
      <div className={`flex shrink-0 items-center justify-between gap-2 px-6 py-4 ${error ? "" : "border-t border-line"}`}>
        <span className="text-[13px] text-soft">{online ? "Passwords go to your keychain and nowhere else." : ""}</span>
        <span className="flex gap-2">
          <Dialog.Close asChild><Button>Cancel</Button></Dialog.Close>
          <Button look="solid" type="submit" busy={busy}>{busy ? "Connecting" : old ? "Save" : "Connect"}</Button>
        </span>
      </div>
    </form>
  );
}

function Ready({ connection }: { connection: Connection }) {
  const [result, setResult] = useState<CheckUp | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const started = useRef(false);
  const check = () => {
    setBusy(true); setError("");
    api.checkConnection(connection.id).then(setResult, (e) => setError(String(e))).finally(() => setBusy(false));
  };
  if (!started.current) { started.current = true; queueMicrotask(check); }
  return (
    <div className="overflow-y-auto p-6">
      <Dialog.Title className="text-[20px] font-semibold tracking-tight">{connection.name} is added</Dialog.Title>
      <div className="mt-4 min-h-24 space-y-4" aria-live="polite">
        {!result && busy && <p className="text-soft">Checking that previews can be made</p>}
        {result && <CheckResult result={result} />}
        {error && <Notice tone="danger">{error}</Notice>}
        <p className="text-soft">Agents can now ask for changes to {connection.name}. They cannot read its rows unless you allow it in Databases.</p>
      </div>
      <div className="mt-6 flex justify-end gap-2">
        {((result && result.problems.length > 0) || error) && <Button busy={busy} onClick={check}>Check again</Button>}
        <Dialog.Close asChild><Button look="solid">Done</Button></Dialog.Close>
      </div>
    </div>
  );
}

/** Adds a database, or edits `old`. */
export function DatabaseDialog({ trigger, providers, unsupported, old, onDone, shown: given, onShown }: {
  trigger?: ReactNode; providers: Provider[]; unsupported: Unsupported[]; old?: Connection; onDone: () => void; shown?: boolean; onShown?: (shown: boolean) => void;
}) {
  const [own, setOwn] = useState(false);
  const shown = given ?? own;
  const [picked, setPicked] = useState<Provider | null>(null);
  const [start, setStart] = useState<{ kind: Kind; target: Target; password: string | null }>();
  const [saved, setSaved] = useState<Connection | null>(null);
  const show = (next: boolean) => {
    setPicked(null); setStart(undefined); setSaved(null);
    setOwn(next); onShown?.(next);
  };
  const provider = old ? providerOf(providers, old.kind, old.target) : picked;
  return (
    <Dialog.Root open={shown} onOpenChange={show}>
      {trigger && <Dialog.Trigger asChild>{trigger}</Dialog.Trigger>}
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-30 bg-black/40" />
        <Dialog.Content aria-describedby={undefined} onInteractOutside={(e) => e.preventDefault()}
          className={`fixed top-1/2 left-1/2 z-30 flex max-h-[90vh] max-w-[94vw] -translate-1/2 flex-col overflow-hidden rounded-2xl border border-line bg-raised shadow-2xl ${saved || provider ? "w-[560px]" : "w-[720px]"}`}>
          {saved ? <Ready connection={saved} />
            : provider ? (
              <Form key={`${provider.id} ${start ? "read" : ""}`} providers={providers} provider={provider} old={old} start={start}
                onProvider={(p, s) => { setStart(s); setPicked(p); }} onBack={old ? undefined : () => { setPicked(null); setStart(undefined); }}
                onSaved={(c) => { onDone(); if (old) show(false); else setSaved(c); }} />
            ) : <Picker providers={providers} unsupported={unsupported} onPick={setPicked} />}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
