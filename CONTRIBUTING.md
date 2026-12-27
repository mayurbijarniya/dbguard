# Contributing

## Layout

| Folder | What |
|---|---|
| `crates/dbguard-core` | Safety rules, history, encryption, and everything without a database |
| `crates/dbguard-connectors` | One module for each kind of database, previews, backups, tunnels |
| `crates/dbguard-mcp` | The small program that agents start. It has no passwords and reaches no database |
| `src-tauri` | The app: window, tray, keychain, and the commands for the screens |
| `src` | The screens, in React and TypeScript |
| `website` | The page at [dbguard.mayur.app](https://dbguard.mayur.app). Plain HTML and a little TypeScript |
| `scripts` | Building, checking and the version number |
| `.github` | Checks for each change, releases, and publishing the website |

## Run it

```sh
npm ci
cargo build -p dbguard-mcp
npm run tauri dev
```

Set `DBGUARD_HOME` to a folder of your own to keep a trial away from your real data.

The website runs on its own with `npm run website:dev`.

## Build it

You also need what [Tauri needs on your system](https://tauri.app/start/prerequisites/).

```sh
./scripts/build-app.sh --dmg   # on a Mac
node scripts/build.mjs         # on Windows or Linux
```

The results are in `release`. To publish a version, see [Releasing](docs/RELEASING.md).

## Test it

```sh
./scripts/check.sh           # everything
./scripts/check.sh --quick   # without the suites that start database servers
```

The suites start their own private servers and delete them again, so PostgreSQL, MySQL, MariaDB and
MongoDB must be installed. They never touch a database that is already running. These need more, and are
left out by default. The start of each file says how to run it:

| Test | Needs |
|---|---|
| `tests/sqlserver.rs` | A SQL Server in a container |
| `tests/online_live.rs` | An empty test project at Neon or Supabase |
| `tests/real_agents.rs` | Claude Code or Codex, and your own allowance |
| The end of `tests/migrations.rs` | The real Prisma and Drizzle |

On Windows, previews use a port instead of a socket. `DBGUARD_USE_PORT=1` tries that on other systems, in
builds for testing only.

## Rules for changes

- A check that fails, or cannot be made, must never count as passed.
- Agents get no command that approves, undoes or loosens anything.
- Passwords go to the keychain only, never into files, logs, errors or a command line.
- Every new kind of change needs a test that rejects it, applies it once, undoes it, and meets a newer
  edit.
- Test with made-up data only.
- `cargo fmt`, `cargo clippy -- -D warnings`, `npx tsc --noEmit` and `npx vitest run` must be clean.
