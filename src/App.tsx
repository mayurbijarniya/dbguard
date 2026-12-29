import { MAC, SIDEBAR, keys } from "./platform";
import { listen } from "@tauri-apps/api/event";
import { Bot, ChevronLeft, CircleCheck, Database, History as HistoryIcon, PanelLeft, PauseCircle, Radar, Search, Settings as SettingsIcon, ShieldCheck, X } from "lucide-react";
import { useCallback, useEffect, useEffectEvent, useState } from "react";
import { type Agents as AgentList, api, type Change, type Connection, type Overview, type Provider, type Unsupported } from "./api";
import { Agents, EXAMPLE } from "./Agents";
import { ChangeScreen } from "./ChangeScreen";
import { Databases } from "./Databases";
import { timeLeft } from "./format";
import { History } from "./History";
import { type Command, Palette } from "./Palette";
import { Protection } from "./Protection";
import { Settings } from "./Settings";
import { Shortcuts } from "./Shortcuts";
import { changeZoom, saveTheme, type Theme } from "./theme";
import { Button, CopyBlock, EnvironmentTag, Notice, Safe } from "./ui";
import { Welcome } from "./Welcome";

export type Screen = "approvals" | "history" | "databases" | "agents" | "protection" | "settings";
const NAV: { screen: Screen; label: string; icon: typeof Database }[] = [
  { screen: "approvals", label: "Approvals", icon: ShieldCheck },
  { screen: "history", label: "History", icon: HistoryIcon },
  { screen: "databases", label: "Databases", icon: Database },
  { screen: "agents", label: "Agents", icon: Bot },
  { screen: "protection", label: "Protection", icon: Radar },
  { screen: "settings", label: "Settings", icon: SettingsIcon },
];
const KEYS: Record<string, string> = { k: "palette", "/": "shortcuts", n: "add", f: "find", ",": "settings", "=": "zoom-in", "+": "zoom-in", "-": "zoom-out", "0": "zoom-reset" };
const OPEN = ["RECEIVED", "PREVIEWING", "WAITING", "APPLYING"];

function Step({ done, n, title, children }: { done: boolean; n: number; title: string; children: React.ReactNode }) {
  return (
    <li className="flex gap-4 px-5 py-4">
      <span className={`mt-px grid size-6 shrink-0 place-items-center rounded-full text-[13px] font-semibold ${done ? "text-good" : "bg-ink/8"}`}>{done ? <CircleCheck size={20} aria-label="Done" /> : n}</span>
      <div className="min-w-0 flex-1">
        <div className={`font-medium ${done ? "text-soft" : ""}`}>{title}</div>
        {!done && <div className="mt-1 text-soft">{children}</div>}
      </div>
    </li>
  );
}

/** Nothing waits. New users see what is still missing. */
function Quiet({ paused, connections, onAdd, onSample, go }: { paused: boolean; connections: Connection[]; onAdd: () => void; onSample: () => void; go: (s: Screen) => void }) {
  const [agents, setAgents] = useState<AgentList | null>(null);
  useEffect(() => { api.agents().then(setAgents, () => {}); }, []);
  const connected = agents?.agents.filter((a) => a.state === "on") ?? [];
  const ready = connections.length > 0 && connected.length > 0;
  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto max-w-2xl px-8 pt-[14vh] pb-16">
        <h1 className="text-[32px] leading-tight font-semibold tracking-tight">{ready ? "Nothing is waiting for you." : "Let's get you set up."}</h1>
        <p className="mt-2 mb-8 max-w-lg text-[16px] text-soft">{paused ? "Agents are paused, so their requests are refused. Press Resume to let them work again." : "When an agent wants to change data, the real effect appears here first. Nothing is saved until you approve it."}</p>
        {agents && !(ready && paused) && (ready ? (
          <>
            <p className="mb-2 text-soft">Ask {connected[0]!.name} for something, such as:</p>
            <CopyBlock text={EXAMPLE} />
          </>
        ) : (
          <ol className="divide-y divide-line rounded-xl border border-line bg-raised">
            <Step n={1} done={connections.length > 0} title="Add a database">
              <p>SQLite, PostgreSQL, MySQL, MariaDB, MongoDB or SQL Server, on this computer or online.</p>
              <div className="mt-3 flex gap-2"><Button look="solid" onClick={onAdd}>Add database</Button><Button onClick={onSample}>Try a sample shop</Button></div>
            </Step>
            <Step n={2} done={connected.length > 0} title="Connect an AI agent">
              <p>Claude Code, Codex, Cursor and others, with one click.</p>
              <div className="mt-3"><Button look={connections.length ? "solid" : "plain"} onClick={() => go("agents")}>Connect an agent</Button></div>
            </Step>
            <Step n={3} done={false} title="Ask it for a change"><p>The change then appears on this screen, and you decide.</p></Step>
          </ol>
        ))}
      </div>
    </div>
  );
}

const SIDE = { min: 200, usual: 232, max: 340 };

export function App() {
  const [side, setSide] = useState(() => Number(localStorage.getItem("side")) || SIDE.usual);
  const resize = (to: number) => {
    const width = Math.min(SIDE.max, Math.max(SIDE.min, Math.round(to)));
    setSide(width);
    localStorage.setItem("side", String(width));
  };
  const [screen, setScreen] = useState<Screen>("approvals");
  const [picked, setPicked] = useState<string | null>(null);
  const [changes, setChanges] = useState<Change[]>([]);
  const [connections, setConnections] = useState<Connection[] | null>(null);
  const [overview, setOverview] = useState<Overview | null>(null);
  const [[providers, unsupported], setProviders] = useState<[Provider[], Unsupported[]]>([[], []]);
  const [notices, setNotices] = useState<string[]>([]);
  const [intro, setIntro] = useState(false);
  const [adding, setAdding] = useState(false);
  const [palette, setPalette] = useState(false);
  const [help, setHelp] = useState(false);
  const [wanted, setWanted] = useState("");
  const [focus, setFocus] = useState(0);
  const [look, setLook] = useState(0);
  const [hidden, setHidden] = useState(() => localStorage.getItem("sideHidden") === "1");
  const [version, setVersion] = useState(0);
  const [now, setNow] = useState(Date.now);
  const [error, setError] = useState("");

  const refresh = useCallback(() => {
    Promise.all([api.changes(), api.connections(), api.overview(), api.notices()]).then(
      ([c, d, o, n]) => { setChanges(c); setConnections(d); setOverview(o); setNotices(n); setVersion((v) => v + 1); setError(""); },
      (e) => setError(String(e)),
    );
  }, []);
  const go = useCallback((next: Screen) => { setScreen(next); setPicked(null); setAdding(false); setWanted(""); setFocus(0); setLook(0); }, []);

  useEffect(() => {
    refresh();
    api.providers().then(setProviders, (e) => setError(String(e)));
    const stops = [listen("changed", refresh)];
    return () => { for (const stop of stops) void stop.then((off) => off()); };
  }, [refresh, go]);
  const hide = (on: boolean) => { setHidden(on); localStorage.setItem("sideHidden", on ? "1" : ""); };
  /** Everything that a key or the menu of the Mac can ask for. */
  const act = useEffectEvent((what: string) => {
    if (what.startsWith("zoom-")) return changeZoom({ "zoom-in": 1, "zoom-out": -1 }[what] ?? 0);
    if (what.startsWith("theme-")) return saveTheme(what.slice(6) as Theme);
    // A form that is open must not vanish with what was typed into it.
    const busy = document.querySelector("[role=dialog], [role=alertdialog]");
    if (introOpen || (busy && !(what === "palette" && busy.id === "palette"))) return;
    if (what === "palette") setPalette((on) => !on);
    else if (what === "shortcuts") setHelp(true);
    else if (what === "intro") setIntro(true);
    else if (what === "sidebar") hide(!hidden);
    else if (what === "add") add();
    else if (what === "updates") lookForUpdates();
    else if (what === "find") { if (screen !== "history" || picked) go("history"); setFocus((n) => n + 1); }
    else if (NAV.some((n) => n.screen === what)) go(what as Screen);
  });
  useEffect(() => {
    const press = (e: KeyboardEvent) => {
      // Control with a letter moves the cursor in every text field of a Mac.
      if (!(MAC ? e.metaKey : e.ctrlKey) || e.altKey) return;
      const what = (MAC ? e.ctrlKey && e.key === "s" : e.key === "b") ? "sidebar" : MAC && e.ctrlKey ? undefined : KEYS[e.key] ?? NAV[Number(e.key) - 1]?.screen;
      // What is used here does not reach the menu, so nothing happens twice.
      if (what) { e.preventDefault(); act(what); }
    };
    window.addEventListener("keydown", press);
    const stop = listen<string>("menu", (e) => act(e.payload));
    return () => { window.removeEventListener("keydown", press); void stop.then((off) => off()); };
  }, []);
  const open = changes.filter((c) => OPEN.includes(c.status)).reverse();
  useEffect(() => {
    if (open.length === 0) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [open.length]);

  // Stay on a change after deciding it, so its result can be read.
  const current = picked ?? open[0]?.id ?? null;
  useEffect(() => {
    if (screen === "approvals" && !picked && current) setPicked(current);
  }, [screen, picked, current]);

  const environmentOf = (c: Change) => connections?.find((d) => d.id === c.connectionId)?.shownAs;
  const settings = overview?.settings;
  const introOpen = !!settings && (intro || !settings.welcomed);
  const save = (part: Partial<Overview["settings"]>) => {
    if (settings) api.saveSettings({ ...settings, ...part }).then(refresh, (e) => setError(String(e)));
  };
  const sample = () => { go("approvals"); api.trySample().then(refresh, (e) => setError(String(e))); };
  const lookForUpdates = () => { go("settings"); setLook(Date.now()); };
  const add = () => { go("databases"); setAdding(true); };
  const welcomeDone = (next: "" | "sample" | "add") => {
    setIntro(false);
    if (!settings?.welcomed) save({ welcomed: true });
    if (next === "sample") sample();
    if (next === "add") add();
  };

  const commands: Command[] = [
    ...open.map((c) => ({ group: "Waiting for you", label: c.summary || "Trying this on a copy", hint: c.connectionName, run: () => { setScreen("approvals"); setPicked(c.id); } })),
    ...NAV.map((n, i) => ({ group: "Go to", label: n.label, hint: keys(`⌘${i + 1}`), run: () => go(n.screen) })),
    { group: "Do", label: "Add a database", hint: keys("⌘N"), run: add },
    { group: "Do", label: hidden ? "Show the sidebar" : "Hide the sidebar", hint: keys(SIDEBAR), run: () => hide(!hidden) },
    { group: "Do", label: "Keyboard shortcuts", hint: keys("⌘/"), run: () => setHelp(true) },
    { group: "Do", label: settings?.paused ? "Let agents work again" : "Pause agents", hint: "", run: () => save({ paused: !settings?.paused }) },
    { group: "Do", label: "Check for updates", hint: "", run: lookForUpdates },
    ...(["system", "light", "dark"] as const).map((t) => ({ group: "Do", label: `Use the ${t} appearance`, hint: "", run: () => saveTheme(t) })),
    ...changes.filter((c) => !OPEN.includes(c.status)).slice(0, 200).map((c) => ({ group: "History", label: c.summary || c.statement.slice(0, 120), hint: c.connectionName, onlyFound: true, run: () => { setScreen("history"); setPicked(c.id); } })),
  ];

  return (
    <div className="grid h-full" style={{ gridTemplateColumns: hidden ? "minmax(0, 1fr)" : `min(${side}px, 27vw) minmax(0, 1fr)` }}>
      <button type="button" inert={introOpen} aria-label={hidden ? "Show the sidebar" : "Hide the sidebar"} aria-expanded={!hidden} title={`${hidden ? "Show" : "Hide"} the sidebar (${keys(SIDEBAR)})`} onClick={() => hide(!hidden)}
        style={{ left: `calc(${MAC ? 76 : 14}px / var(--zoom, 1))`, top: "calc(4px / var(--zoom, 1))" }} // beside the window's own buttons, which do not grow
        className="fixed z-30 grid size-6 place-items-center rounded-md text-soft hover:bg-ink/8 hover:text-ink">
        <PanelLeft size={16} />{hidden && open.length > 0 && <i className="absolute -top-0.5 -right-0.5 size-2 rounded-full bg-accent-solid" aria-hidden />}
      </button>
      <aside hidden={hidden} inert={introOpen} className="relative flex min-h-0 flex-col border-r border-line bg-side [[hidden]]:hidden">
        <div role="separator" aria-orientation="vertical" aria-label="Width of the sidebar" tabIndex={0}
          aria-valuemin={SIDE.min} aria-valuemax={SIDE.max} aria-valuenow={side}
          className="absolute inset-y-0 -right-1 z-20 w-2 cursor-col-resize hover:bg-ink/8 focus-visible:bg-ink/15"
          onPointerDown={(e) => { e.preventDefault(); e.currentTarget.setPointerCapture(e.pointerId); }}
          onPointerMove={(e) => { if (e.currentTarget.hasPointerCapture(e.pointerId)) resize(e.clientX); }}
          onDoubleClick={() => resize(SIDE.usual)}
          onKeyDown={(e) => { if (e.key === "ArrowLeft") resize(side - 16); if (e.key === "ArrowRight") resize(side + 16); }} />
        <div data-tauri-drag-region className="h-12 shrink-0" />
        <button type="button" onClick={() => setPalette(true)} className="mx-3 mb-3 flex h-8 items-center gap-2.5 rounded-lg border border-line bg-raised px-2.5 text-soft hover:text-ink">
          <Search size={14} aria-hidden />Search<kbd className="ml-auto font-sans text-[12px]">{keys("⌘K")}</kbd>
        </button>
        <nav className="space-y-0.5 px-3" aria-label="Main">
          {NAV.map(({ screen: s, label, icon: Icon }) => (
            <button key={s} type="button" aria-current={screen === s ? "page" : undefined} onClick={() => go(s)}
              className={`flex h-8 w-full items-center gap-2.5 rounded-lg px-2.5 font-medium ${screen === s ? "bg-ink/8 text-ink" : "text-soft hover:text-ink"}`}>
              <Icon size={16} />{label}
              {s === "approvals" && open.length > 0 && <span className="ml-auto rounded-full bg-accent-solid px-1.5 text-[12px] leading-5 font-semibold text-white tabular-nums">{open.length}</span>}
            </button>
          ))}
        </nav>
        <div className="mt-6 min-h-0 flex-1 overflow-y-auto px-3 pb-3">
          {open.length > 0 && <h2 className="mb-1.5 px-2.5 text-[13px] text-soft">Waiting for you</h2>}
          {open.map((c) => (
            <button key={c.id} type="button" onClick={() => { setScreen("approvals"); setPicked(c.id); }}
              className={`mb-1 block w-full rounded-lg px-2.5 py-2 text-left ${current === c.id && screen === "approvals" ? "bg-raised ring-1 ring-line" : "hover:bg-ink/5"}`}>
              <span className="line-clamp-2 text-[13px] leading-snug font-medium">{c.summary || "Trying this on a copy"}</span>
              <span className="mt-0.5 flex justify-between gap-2 text-[13px] text-soft">
                <span className="flex min-w-0 items-center gap-1.5"><span className="truncate">{c.connectionName}</span>{environmentOf(c) === "production" && <EnvironmentTag environment="production" />}</span>
                {c.status === "WAITING" && c.expiresAt && <span className="tabular-nums">{timeLeft(c.expiresAt, now)}</span>}
              </span>
            </button>
          ))}
        </div>
        {overview?.newer && (
          <div className="border-t border-line p-3">
            <div className="flex items-center justify-between gap-2 rounded-lg bg-ink/5 py-1.5 pr-1.5 pl-3">
              <span className="min-w-0 truncate font-medium">Version {overview.newer}</span>
              <Button look="quiet" className="h-7 px-2" onClick={lookForUpdates}>Update</Button>
            </div>
          </div>
        )}
        {settings?.paused && (
          <div className="border-t border-line p-3">
            <div className="flex items-center justify-between gap-2 rounded-lg bg-change-wash py-1.5 pr-1.5 pl-3 text-change">
              <span className="flex items-center gap-2 font-medium"><PauseCircle size={16} />Paused</span>
              <Button look="quiet" className="h-7 px-2 text-change hover:text-change" onClick={() => save({ paused: false })}>Resume</Button>
            </div>
          </div>
        )}
      </aside>

      <main inert={introOpen} className="relative flex min-h-0 flex-col">
        <div data-tauri-drag-region className="absolute inset-x-0 top-0 z-10 h-9" />
        {(error || notices.length > 0) && (
          <div className="mx-8 mt-10 -mb-6 shrink-0 space-y-2">
            {error && <Notice tone="danger">{error}</Notice>}
            {notices.length > 0 && (
              <Notice tone="change">
                <div className="flex items-start justify-between gap-4">
                  <div className="space-y-1">{notices.map((n) => <p key={n}>{n}</p>)}</div>
                  <button type="button" aria-label="Close" className="mt-0.5 rounded p-0.5 hover:bg-ink/8" onClick={() => api.clearNotices().then(refresh, () => {})}><X size={16} /></button>
                </div>
              </Notice>
            )}
          </div>
        )}
        <div className="relative min-h-0 flex-1">
          <Safe key={screen}>
            {screen === "approvals" && (current ? <ChangeScreen key={current} id={current} version={version} askWho={!!settings?.askWho} connections={connections ?? []} app={overview?.version ?? ""} /> : connections && <Quiet paused={!!settings?.paused} connections={connections} onAdd={add} onSample={sample} go={go} />)}
            {screen === "history" && (picked ? (
              <>
                <Button look="quiet" className={`absolute top-3 z-20 h-8 pl-1.5 ${hidden ? (MAC ? "left-28" : "left-12") : "left-4"}`} onClick={() => setPicked(null)}><ChevronLeft size={16} />History</Button>
                <ChangeScreen key={picked} id={picked} version={version} askWho={!!settings?.askWho} connections={connections ?? []} app={overview?.version ?? ""} />
              </>
            ) : <History key={wanted} start={wanted} focus={focus} version={version} onOpen={setPicked} />)}
            {screen === "databases" && providers.length > 0 && <Databases connections={connections ?? []} providers={providers} unsupported={unsupported} adding={adding} onAdding={setAdding} onChange={refresh} />}
            {screen === "agents" && <Agents onProtection={() => go("protection")} />}
            {screen === "protection" && overview && connections && <Protection overview={overview} connections={connections} onChange={refresh} go={go} />}
            {screen === "settings" && <Settings version={version} look={look} onChange={refresh} onIntro={() => setIntro(true)} onShortcuts={() => setHelp(true)} />}
          </Safe>
        </div>
      </main>
      <Palette shown={palette && !introOpen} onShown={setPalette} commands={commands} onSearch={(text) => { go("history"); setWanted(text); }} />
      <Shortcuts shown={help && !introOpen} onShown={setHelp} />
      {introOpen && <Welcome onDone={welcomeDone} />}
    </div>
  );
}
