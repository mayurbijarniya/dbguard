import { ArrowRight, Bot, Check, Database, Lock, Undo2, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { type ReactNode, useCallback, useEffect, useState } from "react";
import { Button } from "./ui";

const ROWS = 24;
const GONE = [2, 3, 7, 11, 16, 17, 21];

/** A table drawn as marks. Taken-away rows leave their place behind. */
function Marks({ gone, back }: { gone: boolean; back?: boolean }) {
  return (
    <div className="grid grid-cols-8 gap-1.5" aria-hidden>
      {Array.from({ length: ROWS }, (_, i) => {
        const off = gone && GONE.includes(i);
        return (
          <i key={i} className="relative h-6 w-3.5">
            {off && <i className="absolute inset-0 rounded-[4px] border border-dashed border-danger" />}
            <motion.i className="absolute inset-0 rounded-[4px] bg-accent-solid" initial={{ opacity: back && GONE.includes(i) ? 0 : 1 }} animate={{ opacity: off ? 0 : 1 }}
              transition={{ duration: 0.25, delay: GONE.includes(i) ? 0.35 + i * 0.02 : 0 }} />
          </i>
        );
      })}
    </div>
  );
}

function Card({ title, children, tone = "" }: { title: ReactNode; children: ReactNode; tone?: string }) {
  return (
    <div className={`rounded-xl border bg-raised p-5 ${tone || "border-line"}`}>
      <div className="mb-4 flex items-center gap-2 font-medium">{title}</div>
      {children}
    </div>
  );
}

function Path() {
  const box = "flex h-24 w-36 flex-col items-center justify-center gap-2 rounded-xl border bg-raised font-medium";
  const line = (delay: number) => (
    <div className="relative h-px w-16 bg-soft/50" aria-hidden>
      <motion.i className="absolute -top-1 size-2 rounded-full bg-accent-solid" initial={{ left: 0, opacity: 0 }} animate={{ left: ["0%", "88%"], opacity: [0, 1, 1, 0] }} transition={{ duration: 1.1, delay, repeat: Infinity, repeatDelay: 1.9 }} />
    </div>
  );
  return (
    <div className="flex items-center">
      <div className={`${box} border-line`}><Bot size={24} className="text-soft" />AI agent</div>
      {line(0)}
      <div className={`${box} h-32 border-ink`}><span className="grid gap-1" aria-hidden><i className="h-1.5 w-9 rounded-sm bg-ink" /><span className="flex gap-1"><i className="h-1.5 w-5 rounded-sm bg-ink" /><i className="h-1.5 w-3 rounded-sm border border-dashed border-ink" /></span><i className="h-1.5 w-9 rounded-sm bg-ink" /></span>DBGuard<span className="text-[13px] font-normal text-soft">You decide</span></div>
      {line(1.4)}
      <div className={`${box} border-line`}><Database size={24} className="text-soft" />Your data</div>
    </div>
  );
}

function Copy() {
  return (
    <div className="flex items-center gap-6">
      <Card title={<><Lock size={16} className="text-soft" />Your database</>}><Marks gone={false} /><p className="mt-4 text-soft">Not touched</p></Card>
      <ArrowRight className="text-soft" aria-hidden />
      <Card title="A private copy" tone="border-dashed border-soft/60"><Marks gone /><p className="mt-4 text-soft">Tried here, then deleted</p></Card>
    </div>
  );
}

function Decide() {
  return (
    <div className="w-[440px] rounded-xl border border-line bg-raised text-left">
      <div className="p-5">
        <p className="text-[20px] leading-tight font-semibold tracking-tight">3 rows will be deleted from customers.</p>
        <p className="mt-1 text-[16px] text-danger">6 rows will also be deleted from orders.</p>
        <div className="mt-4 divide-y divide-line rounded-lg border border-line font-mono text-[13px]" aria-hidden>
          {["2   Ben Okoye   Lagos", "4   Dev Mehta   Pune", "7   Grace Liu   Taipei"].map((r) => <div key={r} className="px-3 py-1.5 whitespace-pre">{r}</div>)}
        </div>
      </div>
      <div className="flex justify-end gap-2 border-t border-line p-3" aria-hidden>
        <span className="flex h-9 items-center gap-1.5 rounded-lg border border-danger/40 px-3.5 font-medium text-danger"><Check size={16} />Approve</span>
        <span className="flex h-9 items-center gap-1.5 rounded-lg bg-ink px-5 font-medium text-page"><X size={16} />Reject</span>
      </div>
    </div>
  );
}

function Undo() {
  return (
    <div className="flex items-center gap-5">
      <Card title="After a change"><Marks gone /><p className="mt-4 text-soft">7 rows are gone</p></Card>
      <span className="flex flex-col items-center gap-1.5 font-medium" aria-hidden><Undo2 size={20} className="text-accent" />Undo</span>
      <Card title="As it was before"><Marks gone={false} back /><p className="mt-4 text-soft">The same rows are back</p></Card>
    </div>
  );
}

const SLIDES = [
  { title: "Let AI agents work with your data. Keep the last word.", text: "Agents like Claude Code, Codex and Cursor send their database changes to DBGuard. They never get your password.", picture: <Path /> },
  { title: "Every change is tried on a copy first.", text: "DBGuard makes a private copy, runs the change there and measures what really happens. Your database stays as it is.", picture: <Copy /> },
  { title: "See the real effect, then decide.", text: "You see each row that would change, also in linked tables. Nothing is saved until you approve it.", picture: <Decide /> },
  { title: "Changed your mind? Undo it.", text: "The original rows are kept on this computer, encrypted and in two places. If an agent deletes DBGuard's files, they come back.", picture: <Undo /> },
];

/** Shown once to new users, and again from Settings. */
export function Welcome({ onDone }: { onDone: (next: "" | "sample" | "add") => void }) {
  const [at, setAt] = useState(0);
  const slide = SLIDES[at]!;
  const last = at === SLIDES.length - 1;
  const next = useCallback(() => setAt((i) => Math.min(i + 1, SLIDES.length - 1)), []);
  const back = useCallback(() => setAt((i) => Math.max(i - 1, 0)), []);
  useEffect(() => {
    const press = (e: KeyboardEvent) => {
      if (e.key === "ArrowRight") next();
      else if (e.key === "ArrowLeft") back();
      else if (e.key === "Escape") onDone("");
    };
    window.addEventListener("keydown", press);
    return () => window.removeEventListener("keydown", press);
  }, [next, back, onDone]);
  return (
    <div role="dialog" aria-modal="true" aria-label="Introduction" className="fixed inset-0 z-50 flex flex-col bg-page">
      <div data-tauri-drag-region className="h-12 shrink-0" />
      <div className="min-h-0 flex-1 overflow-y-auto" tabIndex={0} role="group" aria-label={slide.title}>
        <AnimatePresence mode="wait" initial={false}>
          <motion.div key={at} initial={{ opacity: 0, x: 16 }} animate={{ opacity: 1, x: 0 }} exit={{ opacity: 0, x: -16 }} transition={{ duration: 0.16 }}
            className="mx-auto flex min-h-full max-w-3xl flex-col items-center justify-center px-8 py-6 text-center">
            <div className="mb-8 flex h-72 items-center">{slide.picture}</div>
            <div className="min-h-36">
            <h1 className="mx-auto max-w-xl text-[32px] leading-[1.15] font-semibold tracking-tight text-balance">{slide.title}</h1>
            <p className="mx-auto mt-3 max-w-lg text-[16px] text-pretty text-soft">{slide.text}</p>
            </div>
          </motion.div>
        </AnimatePresence>
      </div>
      <footer className="grid shrink-0 grid-cols-[1fr_auto_1fr] items-center border-t border-line px-8 py-5">
        <div className="flex gap-2">
          {!last && <Button look="quiet" onClick={() => onDone("")}>Skip</Button>}
          {last && <Button look="quiet" onClick={back}>Back</Button>}
        </div>
        <div className="flex gap-2" role="group" aria-label={`Step ${at + 1} of ${SLIDES.length}`}>
          {SLIDES.map((s, i) => (
            <button key={s.title} type="button" aria-label={`Step ${i + 1}`} aria-current={i === at ? "step" : undefined} onClick={() => setAt(i)} className="grid h-6 place-items-center">
              <i className={`h-1.5 rounded-full transition-all ${i === at ? "w-6 bg-ink" : "w-1.5 bg-soft/50"}`} />
            </button>
          ))}
        </div>
        <div className="flex justify-end gap-2">
          {last ? (
            <><Button onClick={() => onDone("add")}>Add my database</Button><Button look="solid" autoFocus onClick={() => onDone("sample")}>Try a sample shop</Button></>
          ) : <Button key="next" look="solid" className="px-6" autoFocus onClick={next}>Next</Button>}
        </div>
      </footer>
    </div>
  );
}
