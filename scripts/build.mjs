// Builds the installers for Windows or Linux into ./release, with the agent
// program inside. Run it on that system. A Mac uses scripts/build-app.sh.
//
//   node scripts/build.mjs            all kinds for this system
//   node scripts/build.mjs deb        only some: deb, rpm, appimage or nsis
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, readdirSync, rmSync } from "node:fs";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";

if (process.platform === "darwin") {
  console.error("On a Mac, use ./scripts/build-app.sh");
  process.exit(2);
}
process.chdir(fileURLToPath(new URL("..", import.meta.url)));
const run = (program, ...args) => execFileSync(program, args, { stdio: "inherit" });

const triple = /^host: (.+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))[1];
const ending = process.platform === "win32" ? ".exe" : "";
const built = join(process.env.CARGO_TARGET_DIR ?? "target", triple, "release");
const kinds = process.argv.slice(2);

rmSync(join(built, "bundle"), { recursive: true, force: true });
try {
  run("cargo", "build", "--release", "-p", "dbguard-mcp", "--target", triple);
  mkdirSync("src-tauri/binaries", { recursive: true });
  copyFileSync(join(built, `dbguard-mcp${ending}`), `src-tauri/binaries/dbguard-mcp-${triple}${ending}`);
  // Through node itself, because Windows cannot start npm's scripts directly.
  run(process.execPath, "node_modules/@tauri-apps/cli/tauri.js", "build", "--target", triple,
    "--config", "src-tauri/tauri.bundle.json", ...(kinds.length ? ["--bundles", kinds.join(",")] : []));
} finally {
  rmSync("src-tauri/binaries", { recursive: true, force: true });
}

// The same names in every version, because the website links to them.
const chip = process.arch === "arm64" ? "arm64" : "x64";
const names = { exe: `DBGuard-windows-${chip}-setup.exe`, deb: `DBGuard-linux-${chip}.deb`, rpm: `DBGuard-linux-${chip}.rpm`, AppImage: `DBGuard-linux-${chip}.AppImage` };
mkdirSync("release", { recursive: true });
let made = 0;
for (const kind of readdirSync(join(built, "bundle"))) {
  for (const file of readdirSync(join(built, "bundle", kind))) {
    const name = names[extname(file).slice(1)];
    if (!name) continue;
    copyFileSync(join(built, "bundle", kind, file), join("release", name));
    console.log(`Built release/${name}`);
    made += 1;
  }
}
if (!made) throw new Error("No installer was made.");
