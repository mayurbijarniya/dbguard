import { Search } from "lucide-react";
import { Dialog } from "radix-ui";
import { useEffect, useRef, useState } from "react";

export interface Command { group: string; label: string; hint: string; run: () => void; /** Listed only after a search. */ onlyFound?: boolean }

/** Finds screens, changes and actions. Approving is left out on purpose. */
export function Palette({ shown, onShown, commands, onSearch }: { shown: boolean; onShown: (on: boolean) => void; commands: Command[]; /** Looks for the text in the whole history. */ onSearch: (text: string) => void }) {
  const [text, setText] = useState("");
  const [at, setAt] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => { if (shown) { setText(""); setAt(0); } }, [shown]);
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  const found = commands.filter((c) => (words.length > 0 || !c.onlyFound) && words.every((w) => `${c.label} ${c.hint} ${c.group}`.toLowerCase().includes(w))).slice(0, 40);
  if (words.length) found.push({ group: "More", label: `Search the whole history for “${text.trim()}”`, hint: "", run: () => onSearch(text.trim()) });
  const chosen = Math.min(at, found.length - 1);
  useEffect(() => { list.current?.querySelector("[aria-selected=true]")?.scrollIntoView({ block: "nearest" }); }, [chosen]);
  const run = (command?: Command) => { if (command) { onShown(false); command.run(); } };
  return (
    <Dialog.Root open={shown} onOpenChange={onShown}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/30" />
        <Dialog.Content id="palette" aria-describedby={undefined} className="fixed top-[16vh] left-1/2 z-50 flex max-h-[60vh] w-[560px] max-w-[92vw] -translate-x-1/2 flex-col overflow-hidden rounded-2xl border border-line bg-raised shadow-2xl"
          onKeyDown={(e) => {
            const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
            if (step && found.length) { e.preventDefault(); setAt((chosen + step + found.length) % found.length); }
            if (e.key === "Home" && !text) { e.preventDefault(); setAt(0); }
            if (e.key === "End" && !text) { e.preventDefault(); setAt(found.length - 1); }
            if (e.key === "Enter") { e.preventDefault(); run(found[chosen]); }
          }}>
          <Dialog.Title className="sr-only">Search DBGuard</Dialog.Title>
          <div className="flex items-center gap-3 border-b border-line px-4">
            <Search size={16} className="text-soft" aria-hidden />
            <input autoFocus role="combobox" aria-expanded aria-controls="found" aria-activedescendant={found.length ? `found-${chosen}` : undefined} aria-label="Search DBGuard" value={text} onChange={(e) => { setText(e.target.value); setAt(0); }}
              placeholder="Find a screen, a change or an action" className="h-12 flex-1 bg-transparent text-[15px] outline-none! placeholder:text-soft/70" />
          </div>
          {found.length === 1 && words.length > 0 && <p role="status" className="px-5 pt-4 text-soft">No screen, action or newer change matches.</p>}
          <div ref={list} id="found" role="listbox" aria-label="Results" className="overflow-y-auto p-2">
            {found.map((c, i) => (
              <div key={`${c.group} ${c.label} ${i}`} role="presentation">
                {c.group !== found[i - 1]?.group && <div role="presentation" className="px-3 pt-2 pb-1 text-[13px] text-soft">{c.group}</div>}
                <div id={`found-${i}`} role="option" aria-selected={i === chosen} onMouseMove={() => setAt(i)} onClick={() => run(c)}
                  className={`flex h-9 items-center justify-between gap-4 rounded-lg px-3 ${i === chosen ? "bg-ink/8" : ""}`}>
                  <span className="truncate">{c.label}</span><span className="shrink-0 text-[13px] text-soft">{c.hint}</span>
                </div>
              </div>
            ))}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
