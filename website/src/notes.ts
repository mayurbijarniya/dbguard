/** Release notes are Markdown from GitHub. Only headings, lists, bold, code and links are read, and
 *  everything becomes text nodes, so nothing in them can run. */
export type Part = { text: string; look?: "strong" | "em" | "code"; to?: string };
export type Block = { kind: "h3" | "p"; parts: Part[] } | { kind: "ul"; items: Part[][] };

export function parts(line: string): Part[] {
  const found: Part[] = [];
  const mark = /\*\*(.+?)\*\*|`([^`]+)`|\[([^\]]+)\]\((https:\/\/[^)\s]+)\)|(https:\/\/[^\s)]+)|\*([^*\s][^*]*)\*/g;
  let end = 0;
  for (const m of line.matchAll(mark)) {
    if (m.index > end) found.push({ text: line.slice(end, m.index) });
    if (m[1]) found.push({ text: m[1], look: "strong" });
    else if (m[2]) found.push({ text: m[2], look: "code" });
    else if (m[6]) found.push({ text: m[6], look: "em" });
    else found.push({ text: m[3] ?? m[5]!.replace("https://", ""), to: m[4] ?? m[5]! });
    end = m.index + m[0].length;
  }
  if (end < line.length) found.push({ text: line.slice(end) });
  return found;
}

export function blocks(markdown: string): Block[] {
  const found: Block[] = [];
  let open: "ul" | "p" | null = null;
  for (const raw of markdown.replace(/<!--[\s\S]*?-->/g, "").split(/\r?\n/)) {
    const line = raw.trim();
    const last = found.at(-1);
    if (!line) { open = null; continue; }
    const item = /^[-*]\s+(.*)/.exec(line);
    if (/^#{1,6}\s/.test(line)) { found.push({ kind: "h3", parts: parts(line.replace(/^#+\s*/, "")) }); open = null; }
    else if (item) {
      if (open === "ul" && last?.kind === "ul") last.items.push(parts(item[1]!));
      else found.push({ kind: "ul", items: [parts(item[1]!)] });
      open = "ul";
    }
    // A long line goes on in the next one.
    else if (open === "ul" && last?.kind === "ul") last.items.at(-1)!.push(...parts(` ${line}`));
    else if (open === "p" && last?.kind === "p") last.parts.push(...parts(` ${line}`));
    else { found.push({ kind: "p", parts: parts(line) }); open = "p"; }
  }
  return found;
}

function draw(into: HTMLElement, list: Part[]) {
  for (const p of list) {
    if (!p.look && !p.to) { into.append(p.text); continue; }
    const el = document.createElement(p.to ? "a" : p.look!);
    el.textContent = p.text;
    if (p.to) (el as HTMLAnchorElement).href = p.to;
    into.append(el);
  }
  return into;
}

function element(b: Block) {
  if (b.kind !== "ul") return draw(document.createElement(b.kind), b.parts);
  const list = document.createElement("ul");
  list.append(...b.items.map((i) => draw(document.createElement("li"), i)));
  return list;
}

/** Each heading becomes one closed row, so that long notes stay short until somebody opens them. */
export function show(markdown: string, into: HTMLElement) {
  const found: HTMLElement[] = [];
  let body: HTMLElement | null = null;
  for (const b of blocks(markdown)) {
    if (b.kind === "h3") {
      const row = document.createElement("details"), title = document.createElement("summary");
      body = document.createElement("div");
      row.append(draw(title, b.parts), body);
      found.push(row);
    } else if (body) body.append(element(b));
    else found.push(element(b));
  }
  into.replaceChildren(...found);
}
