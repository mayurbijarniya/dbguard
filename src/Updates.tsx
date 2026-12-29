import { Download } from "lucide-react";
import { type ReactNode, useEffect, useEffectEvent, useRef, useState } from "react";
import { api, type Overview } from "./api";
import { MAC, WINDOWS } from "./platform";
import { Button, CopyBlock, Setting } from "./ui";

/** Each system replaces the old version in its own way. No copy of it may stay. */
function steps(appImage: string | null): ReactNode[] {
  if (MAC) return [
    "Quit DBGuard. Closing the window is not enough.",
    <>Open the downloaded file, drag DBGuard into Applications, and choose <b>Replace</b>.</>,
    <>Run this once in Terminal, then open DBGuard:<div className="mt-2"><CopyBlock text="xattr -cr /Applications/DBGuard.app" /></div></>,
  ];
  if (WINDOWS) return [
    "Open the downloaded file. If Windows warns you, choose More info, then Run anyway.",
    <>Choose <b>Do not uninstall</b>. The new version then takes the place of the old one, and keeps opening when you log in.</>,
    "Let it close DBGuard, and finish.",
  ];
  if (appImage) return [
    "Quit DBGuard.",
    <>Put the downloaded file in the place of the old one, under the same name:<div className="mt-2"><CopyBlock text={appImage} /></div></>,
    "Make it executable, and open it.",
  ];
  return [
    "Download the same kind of package as before, deb or rpm.",
    "Quit DBGuard, and install the package. It replaces the old version.",
    "Open DBGuard.",
  ];
}

export function Updates({ now, look, onChange }: { now: Overview; look: number; onChange: () => void }) {
  const [state, setState] = useState<"" | "looking" | "newest">("");
  const [error, setError] = useState("");
  const answered = useRef(0);
  const place = useRef<HTMLSpanElement>(null);
  const check = () => {
    setState("looking");
    setError("");
    api.checkUpdates().then((newer) => { setState(newer ? "" : "newest"); onChange(); }, (e) => { setState(""); setError(String(e)); });
  };
  const asked = useEffectEvent(check);
  useEffect(() => {
    if (look === answered.current) return;
    answered.current = look;
    if (!look) return;
    place.current?.scrollIntoView({ block: "center" }); // it is at the end of a long page
    asked();
  }, [look]);
  return (
    <>
      <Setting title={`DBGuard ${now.version}`} control={now.newer
        ? <Button look="solid" onClick={() => { setError(""); api.downloadUpdate().catch((e) => setError(String(e))); }}><Download size={16} />Download {now.newer}</Button>
        : <Button disabled={state === "looking"} onClick={check}>{state === "looking" ? "Checking" : "Check for updates"}</Button>}>
        <span ref={place} role="status">{error || (now.newer ? `Version ${now.newer} is available.` : state === "newest" ? "This is the newest version." : "")}</span>
      </Setting>
      {now.newer && (
        <div className="px-4 py-3.5">
          <ol className="max-w-xl list-decimal space-y-2 pl-5">{steps(now.appImage).map((step, i) => <li key={i} className="pl-1">{step}</li>)}</ol>
          <p className="mt-3 max-w-xl text-soft">Your databases, history and settings stay. Start your agents again afterwards, so that they use the new version too.</p>
        </div>
      )}
    </>
  );
}
