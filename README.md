<div align="center">

<img src="website/public/icon-512.png" width="96" height="96" alt="">

# DBGuard

**See every change your AI agent makes to a database, before it happens.**

[Website](https://dbguard.mayur.app) · [Download](#install) · [Guide](docs/USAGE.md) · [Changelog](CHANGELOG.md)

[![Version](https://img.shields.io/github/v/release/mayurbijarniya/dbguard?label=version&color=2450d8)](https://github.com/mayurbijarniya/dbguard/releases/latest)
[![Checks](https://github.com/mayurbijarniya/dbguard/actions/workflows/ci.yml/badge.svg)](https://github.com/mayurbijarniya/dbguard/actions/workflows/ci.yml)
[![MIT license](https://img.shields.io/badge/license-MIT-2450d8)](LICENSE)
![macOS, Windows, Linux](https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-0b0d12)

https://github.com/user-attachments/assets/a84b2ca4-68d4-4eee-b571-a0d7a822bb4c

</div>

Agents such as Claude Code, Codex and Cursor can change a database faster than anyone can check. DBGuard
stands in between. It tries every change on a private copy, shows you the rows that would really change,
also in linked tables, and saves nothing until you approve.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="website/public/images/approve-dark.webp">
  <img src="website/public/images/approve-light.webp" alt="DBGuard shows that 25 customers and 12 of their orders would be deleted, and waits for approval">
</picture>

- **See the real effect.** "25 customers and 12 of their orders will be deleted", with every row.
- **Decide yourself.** An agent can only propose. It has no command to approve or undo anything.
- **Go back.** Row changes can be undone. A backup comes before a migration that deletes data.
- **Keep passwords away from agents.** They know your databases by name only.

It works with SQLite, PostgreSQL, MySQL, MariaDB, MongoDB and SQL Server, on your own computer or at
services such as Supabase, Neon and AWS. [See all of them](docs/DATABASES.md)

## How it works

1. An agent sends a change to DBGuard over [MCP](https://modelcontextprotocol.io).
2. DBGuard makes a private copy, runs the change there and measures every row that differs.
3. You approve or reject it in the app, with your fingerprint or password if you like.
4. The change runs on the real database, and is saved only if its effect equals the preview. If the data
   moved on in the meantime, nothing is saved.
5. The original rows are kept, so Undo can put them back, unless somebody changed them since.

Two exceptions matter, and the app names them before you approve: a migration that deletes data cannot be
undone, only restored from a backup, and MySQL and MariaDB save a migration step by step.

There is no automatic approval, not even for local databases. A rule that says yes for you is exactly what
an agent would look for.

## How fast it is

| Preview of a change | Time |
|---|---|
| SQLite, 1,000,000 rows | 0.16 s |
| MongoDB, 1,000,000 documents | 2.2 s |
| PostgreSQL, 1,000,000 rows | 3.5 s |
| MySQL, 1,000,000 rows | 14.6 s |
| MariaDB, 1,000,000 rows | 17.3 s |

Measured on a MacBook Air M1 with 8 GB of memory. In the same tests, the preview showed the exact effect
in 350 of 350 linked changes, and Undo brought back the exact data in 449 of 449.
SQL Server is slower, and was measured only up to 10,000 rows. [See all results and how to repeat them](docs/BENCHMARKS.md)

## Install

| System | Download | Then |
|---|---|---|
| **macOS** 14.5 or newer | [Apple silicon](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-mac-arm64.dmg) · [Intel](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-mac-x64.dmg) | Drag DBGuard into Applications, then run the command below once |
| **Windows** 10 and 11 | [Installer](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-windows-x64-setup.exe) | If Windows warns, choose **More info**, then **Run anyway** |
| **Linux**, x64 | [deb](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-linux-x64.deb) · [rpm](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-linux-x64.rpm) · [AppImage](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-linux-x64.AppImage) | `sudo apt install ./DBGuard-linux-x64.deb` |
| **Linux**, ARM64 | [deb](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-linux-arm64.deb) · [rpm](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-linux-arm64.rpm) · [AppImage](https://github.com/mayurbijarniya/dbguard/releases/latest/download/DBGuard-linux-arm64.AppImage) | `sudo apt install ./DBGuard-linux-arm64.deb` |

DBGuard is not signed with a paid certificate, so macOS says that it is damaged or cannot be checked. It
is not. This removes the mark that the browser put on it:

```sh
xattr -cr /Applications/DBGuard.app
```

Then open DBGuard. A short introduction offers a made-up shop to try.

1. Add a database. The app says what a preview needs, such as PostgreSQL's own programs.
2. Connect your agent with one click under **Agents**, and start it again.
3. Ask as usual: *"Use DBGuard to delete the inactive customers in shop."*

DBGuard looks for a new version once a day and tells you. The new one takes the place of the old one, and
your databases, history and settings stay. [How to update](docs/USAGE.md#update)

Something does not work? Please [report it](https://github.com/mayurbijarniya/dbguard/issues).
[See how the systems differ](docs/LIMITATIONS.md#differences-between-systems)

To build it yourself, see [Contributing](CONTRIBUTING.md#build-it).

## Documents

| | |
|---|---|
| [Using DBGuard](docs/USAGE.md) | Agents, limits, backups, migrations and keys |
| [Databases](docs/DATABASES.md) | Services, ways to connect, and what previews need |
| [Benchmarks](docs/BENCHMARKS.md) | How fast it is, what it needs, and how it was measured |
| [Limitations](docs/LIMITATIONS.md) | What DBGuard cannot do. Read this before you trust it |
| [Recovery](docs/RECOVERY.md) | What to do when something went wrong |
| [Security](SECURITY.md) and [privacy](PRIVACY.md) | What it protects against, and where your data goes |
| [Releasing](docs/RELEASING.md) | How a new version is published |
| [Contributing](CONTRIBUTING.md) | How the code is built and tested |
| [Changelog](CHANGELOG.md) | What is new |

## License

[MIT](LICENSE). The names and logos of databases and agents belong to their owners.
