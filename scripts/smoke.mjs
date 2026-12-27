// Starts an installed DBGuard with an empty data folder, and asks it something
// the way an agent does. This proves that the window, the password store and
// the agent program work together on this system.
//
//   node scripts/smoke.mjs PATH_OF_THE_APP_PROGRAM
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";

const program = process.argv[2];
if (!program || !existsSync(program)) { console.error(`There is no program at ${program}`); process.exit(2); }
const folder = mkdtempSync(join(tmpdir(), "dbguard-smoke-"));
const env = { ...process.env, DBGUARD_HOME: join(folder, "data") };
const ending = process.platform === "win32" ? ".exe" : "";
let said = "", ended = false, agent;

// In a group of its own, because an AppImage starts the real program as a second one.
const group = process.platform !== "win32";
const app = spawn(program, [], { env, stdio: ["ignore", "pipe", "pipe"], detached: group });
const stop = (signal) => { try { if (group) process.kill(-app.pid, signal); else app.kill(signal); } catch { /* It has ended. */ } };
for (const stream of [app.stdout, app.stderr]) stream.on("data", (d) => { said += d; });
app.on("exit", (code) => { ended = true; said += `\nThe app ended with ${code}.`; });
app.on("error", (e) => { ended = true; said += e; });

async function until(what, done) {
  for (let i = 0; i < 240; i++) {
    if (ended) throw new Error(`The app stopped before ${what}.`);
    if (await done()) return console.log(`ok  ${what}`);
    await sleep(250);
  }
  throw new Error(`It took too long until ${what}.`);
}

try {
  await until("its history file was made", () => existsSync(join(env.DBGUARD_HOME, "dbguard.db")));
  await sleep(3000);
  // An AppImage keeps the agent program in its data folder.
  const kept = join(env.DBGUARD_HOME, "program", "dbguard-mcp");
  agent = spawn(existsSync(kept) ? kept : join(dirname(program), `dbguard-mcp${ending}`), [], { env, stdio: ["pipe", "pipe", "inherit"] });
  const answers = new Map();
  createInterface({ input: agent.stdout }).on("line", (line) => { const a = JSON.parse(line); answers.set(a.id, a); });
  const send = (message) => agent.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
  send({ id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "smoke", version: "1" } } });
  await until("the agent program answered", () => answers.has(1));
  send({ method: "notifications/initialized" });
  send({ id: 2, method: "tools/list" });
  await until("it listed its tools", () => answers.has(2));
  const tools = answers.get(2).result.tools.map((t) => t.name);
  if (!tools.length || tools.some((t) => /approve|undo|reject/i.test(t))) throw new Error(`These tools are wrong: ${tools}`);
  // The app first tidies up, and lets agents in after that.
  let id = 3, last;
  await until("the app answered the agent", async () => {
    const mine = id++;
    send({ id: mine, method: "tools/call", params: { name: "list_databases", arguments: {} } });
    for (let i = 0; i < 20 && !answers.has(mine); i++) await sleep(100);
    last = answers.get(mine);
    return !!last && !last.error && !last.result.isError;
  }).catch((e) => { throw new Error(`${e.message} Its last answer: ${JSON.stringify(last)}`); });
  await until("it still runs", () => !ended);
  console.log(`Tools: ${tools.join(", ")}`);
} catch (e) {
  console.error(`${e.message}\n${said}`);
  process.exitCode = 1;
} finally {
  agent?.kill();
  stop("SIGTERM"); await sleep(1500); stop("SIGKILL");
  await sleep(500);
  // The second copies of DBGuard's files are locked on a Mac.
  if (process.platform === "darwin") spawnSync("chflags", ["-R", "nouchg", folder]);
  rmSync(folder, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 });
}
