import { MAC, keys } from "./platform";
import { Sheet } from "./ui";

export const SHORTCUTS: [string, string][] = [
  ["⌘K", "Find a screen, a change or an action"],
  ["⌘1 to ⌘6", "Open a screen in the sidebar"],
  ["⌘N", "Add a database"],
  ["⌘F", "Search the history"],
  ["⌘+ and ⌘−", `Larger and smaller. ${keys("⌘0")} is the usual size`],
  ["⌃⌘S", "Show or hide the sidebar"],
  ["⌘,", "Settings"],
  ["⌘/", "This list"],
  ...(MAC ? [["⌘W", "Close the window. DBGuard stays in the menu bar"]] as [string, string][] : []),
];

/** Approve has none on purpose, so that it is never pressed by accident. */
export function Shortcuts({ shown, onShown }: { shown: boolean; onShown: (on: boolean) => void }) {
  return (
    <Sheet title="Keyboard shortcuts" shown={shown} onShown={onShown}>
      <div className="overflow-y-auto px-6 pb-6">
        <dl className="divide-y divide-line">
          {SHORTCUTS.map(([pressed, what]) => <div key={pressed} className="flex justify-between gap-6 py-2.5"><dt>{what}</dt><dd className="shrink-0 font-medium text-soft">{keys(pressed)}</dd></div>)}
        </dl>
        <p className="mt-4 text-soft">Approve has no shortcut, so that nobody presses it by accident.</p>
      </div>
    </Sheet>
  );
}
