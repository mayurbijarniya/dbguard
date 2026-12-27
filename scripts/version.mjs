// Keeps the version the same in every file that names it.
//
//   node scripts/version.mjs             show it, and check that all files agree
//   node scripts/version.mjs 0.2.0       set it everywhere
//   node scripts/version.mjs --check v0.2.0   fail unless all files and the changelog fit this tag
//   node scripts/version.mjs --notes     print what the changelog says about it
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

process.chdir(fileURLToPath(new URL("..", import.meta.url)));
const SEMVER = /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/;
const PLACES = [
  ["package.json", /^(  "version": ")([^"]+)/m],
  ["package-lock.json", /^(  "version": ")([^"]+)/m],
  ["package-lock.json", /^(      "name": "dbguard",\n      "version": ")([^"]+)/m],
  ["src-tauri/tauri.conf.json", /^(  "version": ")([^"]+)/m],
  ["Cargo.toml", /^(version = ")([^"]+)/m],
  ...["app", "connectors", "core", "mcp"].map((c) => ["Cargo.lock", new RegExp(`^(name = "dbguard-${c}"\\nversion = ")([^"]+)`, "m")]),
];
const read = (file) => readFileSync(file, "utf8");
const fail = (why) => { console.error(why); process.exit(1); };

function current() {
  const found = PLACES.map(([file, at]) => [file, at.exec(read(file))?.[2]]);
  const version = found[0][1];
  const other = found.filter(([, v]) => v !== version);
  if (other.length) fail(`These files name another version than ${version}: ${other.map((o) => o.join(" ")).join(", ")}. Run: node scripts/version.mjs ${version}`);
  return version;
}
function notes(version) {
  const [, rest] = read("CHANGELOG.md").split(`\n## ${version}\n`);
  return rest?.split(/\n## /)[0].trim() || fail(`CHANGELOG.md has no part named "## ${version}".`);
}

const [what, tag] = process.argv.slice(2);
if (what === "--check") {
  const version = current();
  if (tag !== `v${version}`) fail(`The tag is ${tag}, but the files say ${version}. Set the version first, commit it, and then make the tag.`);
  notes(version);
  console.log(`Version ${version} is ready.`);
} else if (what === "--notes") console.log(notes(current()));
else if (what) {
  if (!SEMVER.test(what)) fail(`"${what}" is not a version such as 0.2.0 or 0.2.0-beta.1`);
  for (const [file, at] of PLACES) writeFileSync(file, read(file).replace(at, `$1${what}`));
  console.log(`Every file now says ${current()}.`);
} else console.log(current());
