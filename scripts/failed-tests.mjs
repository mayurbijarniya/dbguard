// Shows each failed test of `cargo test` as a note on the GitHub run.
// Usage: node scripts/failed-tests.mjs LOG...
import { readFileSync } from "node:fs";

const MOST = 9; // GitHub shows ten notes of one step.
const notes = [];
for (const path of process.argv.slice(2)) {
  const log = readFileSync(path, "utf8").replaceAll("\r\n", "\n");
  const parts = log.split(/^---- (\S+) stdout ----$/m);
  for (let i = 1; i < parts.length; i += 2)
    notes.push([parts[i], parts[i + 1].split(/^failures:$/m)[0]]);
  if (parts.length === 1 && /^error/m.test(log)) notes.push([path, log.slice(-3000)]);
}
const rest = notes.splice(MOST).map(([name]) => name);
if (rest.length) notes.push(["More failed tests", rest.join("\n")]);

const escape = (text) =>
  text.replaceAll("%", "%25").replaceAll("\r", "%0D").replaceAll("\n", "%0A");
for (const [name, why] of notes)
  console.log(`::error title=${name.replaceAll(":", ".")}::${escape(why.trim().slice(0, 3000))}`);
