import { DOWNLOADS, type Download, type System } from "./site";

export interface Visitor { system: System | null; chip: Download["chip"] | null }

/** Phones and tablets count as unknown, because DBGuard does not run there. */
export function readSystem(agent: string, touchPoints = 0): System | null {
  if (/iPhone|iPad|Android|Mobile/i.test(agent)) return null;
  if (/Mac/i.test(agent)) return touchPoints > 1 ? null : "mac"; // an iPad says that it is a Mac
  if (/Win/i.test(agent)) return "windows";
  return /Linux|X11|CrOS/i.test(agent) ? "linux" : null;
}

export function readChip(agent: string): Download["chip"] | null {
  if (/aarch64|arm64/i.test(agent)) return "arm64";
  // Every Mac says "Intel", so on a Mac it means nothing.
  return !/Mac/i.test(agent) && /x86_64|x64|Win64|amd64/i.test(agent) ? "x64" : null;
}

interface Hints { getHighEntropyValues?: (names: string[]) => Promise<{ architecture?: string }> }

export async function visitor(from: Navigator = navigator): Promise<Visitor> {
  const found: Visitor = { system: readSystem(from.userAgent, from.maxTouchPoints), chip: readChip(from.userAgent) };
  const hints = (from as { userAgentData?: Hints }).userAgentData;
  const more = await hints?.getHighEntropyValues?.(["architecture"]).catch(() => undefined);
  if (more?.architecture === "arm") found.chip = "arm64";
  else if (more?.architecture === "x86") found.chip = "x64";
  return found;
}

/** The first download that fits. Unknown chips get the usual one: Apple's own on a Mac, x64 elsewhere. */
export function best({ system, chip }: Visitor): Download | undefined {
  const list = DOWNLOADS.filter((d) => d.system === system);
  return list.find((d) => d.chip === (chip ?? (system === "mac" ? "arm64" : "x64"))) ?? list[0];
}
