import { Check, Copy, LoaderCircle, X } from "lucide-react";
import { AlertDialog, Dialog, Switch } from "radix-ui";
import { type ButtonHTMLAttributes, Component, type ReactNode, useState } from "react";
import type { Environment, Status } from "./api";
import { ENVIRONMENT, STATUS } from "./format";

const LOOK = {
  solid: "bg-ink text-page hover:opacity-90",
  plain: "border border-line bg-raised text-ink hover:bg-sunken",
  danger: "border border-danger/40 text-danger hover:bg-danger-wash",
  dangerSolid: "bg-danger-solid text-white hover:opacity-90",
  quiet: "text-soft hover:text-ink hover:bg-ink/6",
};

export function Button({ look = "plain", busy = false, className = "", children, disabled, ...rest }: ButtonHTMLAttributes<HTMLButtonElement> & { look?: keyof typeof LOOK; busy?: boolean }) {
  return (
    <button
      type="button"
      disabled={disabled || busy}
      aria-busy={busy || undefined}
      className={`inline-flex h-9 shrink-0 items-center justify-center gap-2 rounded-lg px-3.5 font-medium transition-[background,opacity] disabled:pointer-events-none disabled:opacity-45 ${LOOK[look]} ${className}`}
      {...rest}
    >
      {busy && <LoaderCircle size={16} className="animate-spin" />}
      {children}
    </button>
  );
}

const TONE = {
  plain: "bg-sunken text-soft",
  accent: "bg-accent-wash text-accent",
  danger: "bg-danger-wash text-danger",
  change: "bg-change-wash text-change",
  good: "bg-good-wash text-good",
};

export function StatusTag({ status }: { status: Status }) {
  const { label, tone } = STATUS[status];
  return <span className={`inline-block justify-self-start rounded-md px-2 py-0.5 text-[13px] font-medium ${TONE[tone]}`}>{label}</span>;
}

export function EnvironmentTag({ environment }: { environment: Environment }) {
  const { label, tone } = ENVIRONMENT[environment];
  return <span className={`inline-block shrink-0 rounded-md px-1.5 text-[12px] leading-5 font-medium ${TONE[tone]}`}>{label}</span>;
}

export function Notice({ tone = "plain", children }: { tone?: keyof typeof TONE; children: ReactNode }) {
  return <div role={tone === "danger" ? "alert" : undefined} className={`selectable rounded-lg px-3.5 py-2.5 ${TONE[tone]}`}>{children}</div>;
}

export function CopyBlock({ text }: { text: string }) {
  const [state, setState] = useState<"" | "copied" | "failed">("");
  return (
    <div className="flex items-start gap-2 rounded-lg border border-line bg-sunken py-2 pr-2 pl-3 text-ink">
      <pre className="min-w-0 flex-1 overflow-x-auto py-1.5 font-mono text-[13px] whitespace-pre-wrap">{text}</pre>
      <Button
        look="quiet"
        className="h-8 px-2 text-[13px]"
        aria-label="Copy"
        onClick={() => {
          navigator.clipboard.writeText(text).then(() => setState("copied"), () => setState("failed"));
          setTimeout(() => setState(""), 1500);
        }}
      >
        {state === "failed" ? "Select and copy it" : state ? <><Check size={16} />Copied</> : <Copy size={16} />}
      </Button>
    </div>
  );
}

export function Toggle({ on, onChange, label, disabled }: { on: boolean; onChange: (on: boolean) => void; label: string; disabled?: boolean }) {
  return (
    <Switch.Root checked={on} onCheckedChange={onChange} disabled={disabled} aria-label={label} className="h-5 w-9 shrink-0 rounded-full bg-soft/45 p-0.5 transition-colors disabled:opacity-45 data-[state=checked]:bg-accent-solid">
      <Switch.Thumb className="block size-4 rounded-full bg-white shadow-sm transition-transform data-[state=checked]:translate-x-4" />
    </Switch.Root>
  );
}

/** Two or more choices of which one is always on. */
export function Choice<T extends string>({ value, options, onChange, label }: { value: T; options: { value: T; label: ReactNode }[]; onChange: (value: T) => void; label: string }) {
  const move = (step: number) => {
    const i = options.findIndex((o) => o.value === value);
    onChange(options[(i + step + options.length) % options.length]!.value);
  };
  return (
    <div role="radiogroup" aria-label={label} className="inline-flex max-w-full flex-wrap gap-0.5 rounded-lg bg-ink/6 p-0.5"
      onKeyDown={(e) => {
        const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
        if (!step) return;
        e.preventDefault();
        move(step);
        const group = e.currentTarget;
        requestAnimationFrame(() => group.querySelector<HTMLElement>("[aria-checked=true]")?.focus());
      }}>
      {options.map((o) => (
        <button key={o.value} type="button" role="radio" aria-checked={o.value === value} tabIndex={o.value === value ? 0 : -1} onClick={() => onChange(o.value)}
          className={`flex h-8 items-center gap-2 rounded-md px-3 text-[13px] font-medium ${o.value === value ? "bg-chosen text-ink shadow-sm ring-1 ring-line" : "text-soft hover:text-ink"}`}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

export const field = "h-9 w-full min-w-0 rounded-lg border border-line bg-page px-3 placeholder:text-soft/70";

export function Field({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <label className="block min-w-0">
      <span className="mb-1 block text-soft">{label}</span>
      {children}
      {hint && <span className="mt-1 block text-[13px] text-soft">{hint}</span>}
    </label>
  );
}

/** Asks once more before something that cannot be taken back. */
export function Confirm({ trigger, title, children, action, onConfirm }: { trigger: ReactNode; title: string; children: ReactNode; action: string; onConfirm: () => void }) {
  return (
    <AlertDialog.Root>
      <AlertDialog.Trigger asChild>{trigger}</AlertDialog.Trigger>
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-40 bg-black/40" />
        <AlertDialog.Content className="fixed top-1/2 left-1/2 z-50 w-[420px] max-w-[92vw] -translate-1/2 rounded-2xl border border-line bg-raised p-6 shadow-2xl">
          <AlertDialog.Title className="text-[17px] font-semibold tracking-tight">{title}</AlertDialog.Title>
          <AlertDialog.Description asChild><div className="mt-2 text-soft">{children}</div></AlertDialog.Description>
          <div className="mt-6 flex justify-end gap-2">
            <AlertDialog.Cancel asChild><Button>Cancel</Button></AlertDialog.Cancel>
            <AlertDialog.Action asChild><Button look="dangerSolid" onClick={onConfirm}>{action}</Button></AlertDialog.Action>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}

/** A window over the page, with a form in it. */
export function Sheet({ trigger, title, children, shown, onShown }: { trigger?: ReactNode; title: string; children: ReactNode; shown: boolean; onShown: (on: boolean) => void }) {
  return (
    <Dialog.Root open={shown} onOpenChange={onShown}>
      {trigger && <Dialog.Trigger asChild>{trigger}</Dialog.Trigger>}
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-30 bg-black/40" />
        <Dialog.Content aria-describedby={undefined} onInteractOutside={(e) => e.preventDefault()}
          className="fixed top-1/2 left-1/2 z-40 flex max-h-[88vh] w-[640px] max-w-[94vw] -translate-1/2 flex-col overflow-hidden rounded-2xl border border-line bg-raised shadow-2xl">
          <div className="flex items-center justify-between gap-4 px-6 pt-5 pb-3">
            <Dialog.Title className="truncate text-[20px] font-semibold tracking-tight">{title}</Dialog.Title>
            <Dialog.Close asChild><Button look="quiet" className="-mr-2 size-8 px-0!" aria-label="Close"><X size={18} /></Button></Dialog.Close>
          </div>
          {children}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export function Page({ title, intro, action, children }: { title: string; intro?: ReactNode; action?: ReactNode; children: ReactNode }) {
  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto max-w-4xl px-8 pt-14 pb-16">
        <header className="mb-7 flex items-start justify-between gap-6">
          <div className="min-w-0">
            <h1 className="text-[28px] leading-tight font-semibold tracking-tight">{title}</h1>
            {intro && <p className="mt-1.5 max-w-xl text-pretty text-soft">{intro}</p>}
          </div>
          {action && <div className="shrink-0">{action}</div>}
        </header>
        {children}
      </div>
    </div>
  );
}

export function Heading({ children }: { children: ReactNode }) {
  return <h2 className="mb-3 text-[17px] font-semibold tracking-tight">{children}</h2>;
}

/** A box of rows, each with its text on the left and one control on the right. */
export function Rows({ children }: { children: ReactNode }) {
  return <div className="divide-y divide-line rounded-xl border border-line bg-raised">{children}</div>;
}

export function Setting({ title, children, control }: { title: string; children?: ReactNode; control: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-8 px-4 py-3.5">
      <div className="min-w-0">
        <div className="font-medium">{title}</div>
        {children && <div className="mt-0.5 text-soft">{children}</div>}
      </div>
      <div className="flex shrink-0 items-center gap-2">{control}</div>
    </div>
  );
}

/** A mistake in one screen must not leave an empty window. */
export class Safe extends Component<{ children: ReactNode }, { error: string }> {
  state = { error: "" };
  static getDerivedStateFromError(error: unknown) {
    return { error: String(error) };
  }
  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div className="mx-auto max-w-lg space-y-4 px-8 pt-[20vh]">
        <h1 className="text-[24px] font-semibold tracking-tight">This screen stopped working</h1>
        <p className="text-soft">Nothing was changed in your databases. Load the screen again to go on.</p>
        <Notice tone="danger">{this.state.error}</Notice>
        <Button look="solid" onClick={() => location.reload()}>Load again</Button>
      </div>
    );
  }
}
