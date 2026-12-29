import { show } from "./notes";
import { latest, showSize, type Answer } from "./release";
import { type Download, GITHUB, SYSTEMS, type System } from "./site";
import { best, visitor } from "./system";

const one = <T extends HTMLElement>(what: string) => document.querySelector<T>(what);
const all = <T extends HTMLElement>(what: string) => [...document.querySelectorAll<T>(what)];

/** The three systems, as tabs that also work with the arrow keys and a link such as #windows. */
function tabs() {
  const list = all<HTMLButtonElement>("[role=tab]");
  const pick = (system: string, focus = false) => {
    for (const tab of list) {
      const on = tab.dataset.system === system;
      tab.setAttribute("aria-selected", String(on));
      tab.tabIndex = on ? 0 : -1;
      if (on && focus) tab.focus();
      const panel = document.getElementById(tab.getAttribute("aria-controls")!);
      if (panel) panel.hidden = !on;
    }
  };
  list.forEach((tab, i) => {
    tab.addEventListener("click", () => pick(tab.dataset.system!));
    tab.addEventListener("keydown", (e) => {
      const by = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
      if (by) { e.preventDefault(); pick(list[(i + by + list.length) % list.length]!.dataset.system!, true); }
    });
  });
  const fromLink = () => {
    const system = location.hash.slice(1);
    if (system in SYSTEMS) { pick(system); one("#download")?.scrollIntoView(); return true; }
    return false;
  };
  addEventListener("hashchange", fromLink);
  return { pick, fromLink };
}

function hero(chosen: Download | undefined, phone: boolean) {
  const button = one<HTMLAnchorElement>("#get"), needs = one("#needs");
  if (!button || !needs) return;
  if (!chosen) {
    if (phone) needs.textContent = "DBGuard runs on computers with macOS, Windows or Linux. Open this page there.";
    return;
  }
  const { name, needs: system } = SYSTEMS[chosen.system];
  // Linux has several kinds of packages, so there the list decides.
  button.href = chosen.system === "linux" ? "#linux" : `${GITHUB}/releases/latest/download/${chosen.file}`;
  one("#get-text")!.textContent = `Download for ${name}`;
  needs.textContent = chosen.system === "mac" ? `Apple silicon. ${system}` : system;
  const other = one<HTMLAnchorElement>("#other");
  if (other && chosen.system === "mac") { other.textContent = "Intel Mac, Windows or Linux"; }
}

function fill(answer: Answer) {
  const status = one("#release-status"), notes = one("#notes");
  if (answer.state === "none") {
    document.documentElement.dataset.release = "none";
    const build = document.createElement("a");
    build.href = `${GITHUB}#install`;
    build.textContent = "build it from the source";
    status?.replaceChildren("The first version is coming soon. Until then you can ", build, ".");
    // A file that does not exist yet is no link.
    for (const a of all<HTMLAnchorElement>("[data-file]")) {
      a.removeAttribute("href");
      a.querySelector("[data-word]")!.textContent = "Coming soon";
    }
    const button = one<HTMLAnchorElement>("#get"), other = one("#other");
    if (button) { button.href = "#download"; one("#get-text")!.textContent = "Coming soon"; button.querySelector("svg")?.remove(); }
    if (other) other.textContent = "See all systems";
    if (notes) notes.textContent = "Notes appear here with the first release.";
    return;
  }
  if (answer.state === "unknown") {
    if (status) status.textContent = "GitHub did not say which version is the newest. The buttons still lead to it.";
    if (notes) notes.textContent = "The notes could not be loaded. They are also on GitHub.";
    return;
  }
  const { version, date, page, assets, notes: text } = answer.release;
  const day = date ? new Date(date).toLocaleDateString("en", { dateStyle: "long" }) : "";
  if (status) status.textContent = `Version ${version}${day ? `, released ${day}` : ""}`;
  for (const a of all<HTMLAnchorElement>("[data-file]")) {
    const asset = assets.find((x) => x.name === a.dataset.file);
    const size = a.querySelector("[data-size]"), word = a.querySelector("[data-word]");
    if (asset) { a.href = asset.url; if (size) size.textContent = showSize(asset.size); }
    else {
      // Better a clear word than a link to nothing.
      a.href = page || `${GITHUB}/releases`;
      a.dataset.missing = "";
      if (word) word.textContent = "Not in this version";
    }
  }
  const button = one<HTMLAnchorElement>("#get");
  const wanted = button && assets.find((x) => button.href.endsWith(`/${x.name}`));
  if (button && !button.hash) {
    if (wanted) { button.href = wanted.url; one("#needs")?.append(`. Version ${version}, ${showSize(wanted.size)}`); }
    else button.href = "#download";
  }
  if (notes) { if (text.trim()) show(text, notes); else notes.textContent = "This version has no notes."; }
  one("#notes-title")?.replaceChildren(`What is new in ${version}`);
}

function copyButtons() {
  for (const button of all<HTMLButtonElement>("[data-copy]")) button.addEventListener("click", async () => {
    const text = button.previousElementSibling?.textContent ?? "";
    const worked = await navigator.clipboard?.writeText(text).then(() => true, () => false) ?? false;
    button.textContent = worked ? "Copied" : "Select and copy it";
    setTimeout(() => { button.textContent = "Copy"; }, 2000);
  });
}

/** The film is added when the page is published. Without it, its part stays hidden. */
async function film() {
  const part = one("#film"), video = one<HTMLVideoElement>("#film video"), button = one<HTMLButtonElement>("#film button");
  const source = video?.querySelector("source")?.src;
  if (!part || !video || !button || !source) return;
  const there = await fetch(source, { method: "HEAD" }).then((r) => r.ok && !!r.headers.get("content-type")?.startsWith("video/"), () => false);
  if (!there) return;
  video.controls = false;
  const watch = one("#watch");
  if (watch) watch.hidden = false;
  button.addEventListener("click", () => {
    button.remove();
    video.controls = true;
    video.focus();
    void video.play();
  });
  part.hidden = false;
  if (location.hash === "#film") part.scrollIntoView();
}

/** Calls back with the part of the page that crosses a line, given as a share of the window's height. */
function crossing(parts: HTMLElement[], line: number, tell: (part: HTMLElement, on: boolean) => void) {
  const watch = new IntersectionObserver((seen) => { for (const s of seen) tell(s.target as HTMLElement, s.isIntersecting); },
    { rootMargin: `-${line * 100}% 0px -${99 - line * 100}% 0px` });
  parts.forEach((p) => watch.observe(p));
}

/** The glass header is white on the blue parts, dark or light like the page elsewhere, and narrower once you scroll. */
function header() {
  const top = one(".top"), menu = one("#menu");
  if (!top) return;
  const words = one(".words"), wall = one("#wall"), end = one("footer"), line = 45;
  let last = scrollY;
  const scrolled = () => {
    const dark = wall?.getBoundingClientRect();
    const blue = (!!dark && dark.top < line && dark.bottom > line) || (words?.getBoundingClientRect().bottom ?? 0) > line || (end?.getBoundingClientRect().top ?? line) < line;
    top.dataset.over = blue ? "blue" : "page";
    top.toggleAttribute("data-scrolled", scrollY > 40);
    // It makes room while you read on, and comes back as soon as you scroll up.
    const by = scrollY - last;
    if (Math.abs(by) > 6 || scrollY < 300) { top.toggleAttribute("data-away", by > 0 && scrollY >= 300); last = scrollY; }
  };
  addEventListener("scroll", scrolled, { passive: true });
  addEventListener("resize", scrolled);
  scrolled();
  const links = all<HTMLAnchorElement>(".top nav a[href^='#']");
  crossing(links.map((a) => one(a.hash)).filter((x) => x !== null), 0.4, (part, on) => {
    const link = links.find((a) => a.hash === `#${part.id}`);
    if (on) link?.setAttribute("aria-current", "true"); else link?.removeAttribute("aria-current");
  });
  menu?.addEventListener("click", (e) => { if ((e.target as Element).closest("a")) menu.hidePopover(); });
}

/** The picture beside the four steps shows the step that is being read. */
function story() {
  const stage = one(".stage"), steps = all(".steps li");
  if (!stage || !steps.length) return;
  const show = (step: HTMLElement) => {
    stage.dataset.step = String(steps.indexOf(step) + 1);
    for (const s of steps) s.toggleAttribute("data-on", s === step);
  };
  one(".story")!.dataset.live = "";
  show(steps[0]!);
  // On a phone the picture fills the upper half, so the line is lower there.
  crossing(steps, innerWidth > 860 ? 0.5 : 0.75, (step, on) => { if (on) show(step); });
}

header();
story();
const { pick, fromLink } = tabs();
copyButtons();
void film();
const who = await visitor();
const phone = matchMedia("(pointer: coarse)").matches && !who.system;
hero(best(who), phone);
if (!fromLink()) pick((who.system ?? "mac") satisfies System);
fill(await latest());
