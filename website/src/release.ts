import { LATEST } from "./site";

export interface Asset { name: string; size: number; url: string }
export interface Release { version: string; date: string; notes: string; page: string; assets: Asset[] }
/** `none`: nothing was released yet. `unknown`: GitHub did not answer, or too many questions came from here. */
export type Answer = { state: "found"; release: Release } | { state: "none" } | { state: "unknown" };

const KEPT = "dbguard-release";
const MINUTES = 15;

/** Takes only what the page shows, and refuses anything of another shape. */
export function read(data: unknown): Release | null {
  const d = data as Record<string, unknown> | null;
  if (typeof d?.tag_name !== "string" || typeof d.html_url !== "string" || !Array.isArray(d.assets)) return null;
  const assets = d.assets.flatMap((a: Record<string, unknown> | null) =>
    typeof a?.name === "string" && typeof a.size === "number" && typeof a.browser_download_url === "string" && a.browser_download_url.startsWith("https://github.com/")
      ? [{ name: a.name, size: a.size, url: a.browser_download_url }] : []);
  return {
    version: d.tag_name.replace(/^v/, ""), date: String(d.published_at ?? ""), notes: String(d.body ?? ""),
    page: d.html_url.startsWith("https://github.com/") ? d.html_url : "", assets,
  };
}

/** Kept for a few minutes, because GitHub answers 60 questions per hour and address. */
export async function latest(ask: typeof fetch = fetch, store: Pick<Storage, "getItem" | "setItem"> | null = safeStore()): Promise<Answer> {
  try {
    const kept = JSON.parse(store?.getItem(KEPT) ?? "null") as { at: number; answer: Answer } | null;
    if (kept && Date.now() - kept.at < MINUTES * 60_000) return kept.answer;
  } catch { /* damaged, so ask again */ }
  let answer: Answer = { state: "unknown" };
  try {
    const reply = await ask(LATEST, { headers: { accept: "application/vnd.github+json" }, signal: AbortSignal.timeout(8000) });
    if (reply.status === 404) answer = { state: "none" };
    else if (reply.ok) {
      const release = read(await reply.json());
      if (release) answer = { state: "found", release };
    }
  } catch { /* offline, blocked or too slow */ }
  if (answer.state === "found") try { store?.setItem(KEPT, JSON.stringify({ at: Date.now(), answer })); } catch { /* storage is full or off */ }
  return answer;
}

function safeStore() {
  try { return typeof sessionStorage === "undefined" ? null : sessionStorage; } catch { return null; }
}

export const showSize = (bytes: number) => `${Math.max(1, Math.round(bytes / 1_000_000))} MB`;
