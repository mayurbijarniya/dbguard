import { COMPUTER, PROOF, PROOF_MISSING, TRAY } from "./platform";
import { FolderOpen, Monitor, Moon, Sun } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { api, type Overview, type Settings as Values } from "./api";
import { plural, showSize } from "./format";
import { Updates } from "./Updates";
import { readTheme, saveTheme, type Theme } from "./theme";
import { Button, Choice, Confirm, field, Heading, Notice, Page, Rows, Setting, Toggle } from "./ui";

export function Settings({ version, look, onChange, onIntro, onShortcuts }: { version: number; /** When somebody last asked for a new version, or 0. */ look: number; onChange: () => void; onIntro: () => void; onShortcuts: () => void }) {
  const [now, setNow] = useState<Overview | null>(null);
  const [theme, setTheme] = useState(readTheme);
  const [cleared, setCleared] = useState("");
  const [error, setError] = useState("");
  const load = useCallback(() => { api.overview().then(setNow, (e) => setError(String(e))); }, []);
  useEffect(load, [load, version]);
  const attempt = (work: Promise<unknown>) => { setError(""); work.catch((e) => setError(String(e))).finally(() => { load(); onChange(); }); };
  const save = (part: Partial<Values>) => { if (now) attempt(api.saveSettings({ ...now.settings, ...part })); };
  const s = now?.settings;
  return (
    <Page title="Settings">
      <div className="space-y-10">
        {error && <Notice tone="danger">{error}</Notice>}
        <section>
          <Heading>General</Heading>
          <Rows>
            <Setting title="Appearance" control={
              <Choice<Theme> label="Appearance" value={theme} onChange={(t) => { setTheme(t); saveTheme(t); }}
                options={[{ value: "system", label: <><Monitor size={14} />System</> }, { value: "light", label: <><Sun size={14} />Light</> }, { value: "dark", label: <><Moon size={14} />Dark</> }]} />
            } />
            {s && now && (
              <>
                <Setting title="Tell me when a change is waiting" control={<Toggle label="Tell me when a change is waiting" on={s.notify} onChange={(notify) => save({ notify })} />}>
                  Shows a notification, and brings back a closed window.
                </Setting>
                <Setting title="Open when I log in" control={<Toggle label="Open when I log in" on={now.openAtLogin} onChange={(on) => attempt(api.setOpenAtLogin(on))} />}>
                  DBGuard then waits in the {TRAY}. While it is closed, agents cannot change anything.
                </Setting>
              </>
            )}
          </Rows>
        </section>

        {s && now && (
          <>
            <section>
              <Heading>Protection</Heading>
              <Rows>
                <Setting title="Ask who I am before each change" control={<Toggle label="Ask who I am before each change" disabled={!now.canAskWho} on={s.askWho} onChange={(askWho) => save({ askWho })} />}>
                  {now.canAskWho
                    ? `Approve, Undo and anything that loosens the protection then need ${PROOF}. No program can press the button for you.`
                    : s.askWho ? `This cannot be asked right now, so nothing can be approved or undone. ${PROOF_MISSING}`
                    : PROOF_MISSING}
                </Setting>
                <Setting title="How long a change waits for you" control={
                  <select aria-label="How long a change waits for you" className={`${field} w-40!`} value={s.approvalMinutes} onChange={(e) => save({ approvalMinutes: Number(e.target.value) })}>
                    {[...new Set([1, 5, 10, 15, 30, 60, s.approvalMinutes])].sort((a, b) => a - b).map((n) => <option key={n} value={n}>{plural(n, "minute")}</option>)}
                  </select>
                }>Then it expires, and the agent has to ask again. This counts from the next change on.</Setting>
                <Setting title="Pause agents" control={<Toggle label="Pause agents" on={s.paused} onChange={(paused) => save({ paused })} />}>
                  Everything that agents ask for is refused until you turn this off.
                </Setting>
              </Rows>
            </section>

            <section>
              <Heading>History and undo</Heading>
              <Rows>
                <Setting title="Keep history" control={
                  <select aria-label="Keep history" className={`${field} w-40!`} value={s.keepDays ?? ""} onChange={(e) => save({ keepDays: e.target.value ? Number(e.target.value) : null })}>
                    <option value="">Until I clear it</option><option value="7">7 days</option><option value="30">30 days</option><option value="90">90 days</option><option value="365">1 year</option>
                  </select>
                }>To make undo possible, the original rows stay on this computer, encrypted. Older ones are deleted for good.</Setting>
                <Setting title="Backups to keep of each database" control={
                  <select aria-label="Backups to keep of each database" className={`${field} w-40!`} value={s.keepBackups} onChange={(e) => save({ keepBackups: Number(e.target.value) })}>
                    {[...new Set([1, 3, 5, 10, 20, 50, s.keepBackups])].sort((a, b) => a - b).map((n) => <option key={n} value={n}>{n}</option>)}
                  </select>
                }>The same number again is kept of those from before a change. With the next backup, older ones are deleted for good.</Setting>
                <Setting title="Largest database to copy" control={
                  <select aria-label="Largest database to copy" className={`${field} w-40!`} value={s.largestCopy} onChange={(e) => save({ largestCopy: Number(e.target.value) })}>
                    {[...new Set([1, 2, 5, 10, 20, 50, s.largestCopy])].sort((a, b) => a - b).map((n) => <option key={n} value={n}>{n} GB</option>)}
                  </select>
                }>A preview or backup of a large database takes longer, and needs up to four times its size on this disk for that time.</Setting>
                <Setting title={`Space on this ${COMPUTER}`} control={<span className="tabular-nums">{showSize(now.sizes.history + now.sizes.safety + now.sizes.backups)}</span>}>
                  {showSize(now.sizes.history)} history and undo data, {showSize(now.sizes.safety)} safety copies, {showSize(now.sizes.backups)} backups.
                </Setting>
                <Setting title="Safety copies" control={<Button onClick={() => attempt(api.showFolder(true))}><FolderOpen size={16} />Show</Button>}>
                  Your databases list and undo data are kept a second time, in a separate folder with locked files. If a program deletes DBGuard's data, they are restored from there.
                </Setting>
                <Setting title="Clear history" control={
                  <>
                    <span className="text-soft" role="status">{cleared}</span>
                    <Confirm title="Delete all history and undo data?" action="Delete" trigger={<Button look="danger">Clear</Button>}
                      onConfirm={() => attempt(api.clearHistory().then((n) => setCleared(`Deleted ${plural(n, "change")}`)))}>
                      <p>Changes that were saved stay saved, but they can no longer be undone. This includes the safety copies.</p>
                    </Confirm>
                  </>
                } />
              </Rows>
            </section>

            <section>
              <Heading>About</Heading>
              <Rows>
                <Updates now={now} look={look} onChange={onChange} />
                <Setting title="Look for a new version every day" control={<Toggle label="Look for a new version every day" on={s.checkUpdates} onChange={(checkUpdates) => save({ checkUpdates })} />}>
                  Asks GitHub for the number of the newest version. Nothing is installed without you.
                </Setting>
                <Setting title="Help" control={<><Button onClick={onShortcuts}>Keyboard shortcuts</Button><Button onClick={onIntro}>Show the introduction</Button></>} />
                <Setting title="Data folder" control={<Button onClick={() => attempt(api.showFolder(false))}><FolderOpen size={16} />Show</Button>}>
                  <span className="selectable break-all">{now.dataFolder}</span>
                </Setting>
              </Rows>
              <p className="mt-4 max-w-2xl text-soft">One change can affect up to 10,000 rows in a table. Neon and PlanetScale make their own copies, of any size. A copy is deleted as soon as the preview ends. DBGuard sends nothing about you or your data to anyone.</p>
            </section>
          </>
        )}
      </div>
    </Page>
  );
}
