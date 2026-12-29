import { readFileSync } from "node:fs";
import { expect, test, vi } from "vitest";
import { blocks, parts } from "./notes";
import { latest, read } from "./release";
import { DOWNLOADS } from "./site";
import { best, readChip, readSystem } from "./system";

const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15";
const WINDOWS = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/143.0 Safari/537.36";
const PHONE = "Mozilla/5.0 (Linux; Android 16) AppleWebKit/537.36 Chrome/143.0 Mobile Safari/537.36";
const file = (name: string) => ({ name, size: 1, browser_download_url: `https://github.com/a/b/${name}` });
const release = { tag_name: "v1.2.3", html_url: "https://github.com/a/b", published_at: "2027-01-01T00:00:00Z", body: "", assets: [file("x.dmg")] };
const reply = (status: number, body: unknown) => (() => Promise.resolve(new Response(JSON.stringify(body), { status }))) as typeof fetch;

test("finds the system and the right file", () => {
  expect([readSystem(MAC), readSystem(MAC, 5), readSystem(WINDOWS), readSystem(PHONE)]).toEqual(["mac", null, "windows", null]);
  expect([readChip(MAC), readChip(WINDOWS), readChip("X11; Linux aarch64")]).toEqual([null, "x64", "arm64"]);
  expect(best({ system: "mac", chip: null })?.file).toBe("DBGuard-mac-arm64.dmg");
  expect(best({ system: "mac", chip: "x64" })?.file).toBe("DBGuard-mac-x64.dmg");
  expect(best({ system: "windows", chip: "arm64" })?.file).toBe("DBGuard-windows-x64-setup.exe");
  expect(best({ system: null, chip: null })).toBeUndefined();
});

test("says what GitHub answered, also when it is bad news", async () => {
  expect(await latest(reply(200, release), null)).toMatchObject({ state: "found", release: { version: "1.2.3" } });
  expect(await latest(reply(404, {}), null)).toEqual({ state: "none" });
  expect(await latest(reply(403, {}), null)).toEqual({ state: "unknown" });
  expect(await latest(reply(200, { surprise: true }), null)).toEqual({ state: "unknown" });
  expect(await latest((() => Promise.reject(new Error("offline"))) as typeof fetch, null)).toEqual({ state: "unknown" });
});

test("asks GitHub only once in a while", async () => {
  const kept = new Map<string, string>();
  const store = { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v) };
  const ask = vi.fn(reply(200, release));
  await latest(ask, store);
  await latest(ask, store);
  expect(ask).toHaveBeenCalledTimes(1);
});

test("takes no links to other places", () => {
  expect(read({ ...release, assets: [{ ...file("x"), browser_download_url: "https://evil.example/x" }] })?.assets).toEqual([]);
  expect(parts("[a](javascript:alert(1))")).toEqual([{ text: "[a](javascript:alert(1))" }]);
});

test("reads the changelog's own style", () => {
  expect(blocks("### New\n\n- One\n  goes on\n- **Two** `x`\n\nEnd")).toEqual([
    { kind: "h3", parts: [{ text: "New" }] },
    { kind: "ul", items: [[{ text: "One" }, { text: " goes on" }], [{ text: "Two", look: "strong" }, { text: " " }, { text: "x", look: "code" }]] },
    { kind: "p", parts: [{ text: "End" }] },
  ]);
});

test("reads words in italics, and leaves patterns alone", () => {
  expect(parts("*Ask* uses `*email*` for 2 * 3 * 4")).toEqual([
    { text: "Ask", look: "em" }, { text: " uses " }, { text: "*email*", look: "code" }, { text: " for 2 * 3 * 4" },
  ]);
});

test("the build makes the files that the website links to", () => {
  const scripts = ["scripts/build.mjs", "scripts/build-app.sh"].map((f) => readFileSync(f, "utf8")).join("");
  for (const { file: name, chip } of DOWNLOADS) {
    const pattern = [name.replace(chip, "${chip}"), name.replace(chip, "$chip")];
    expect(pattern.some((p) => scripts.includes(p)), name).toBe(true);
  }
});
