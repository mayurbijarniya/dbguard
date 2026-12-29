# Using DBGuard

## Work with an agent

Connect it under **Agents**, start it again, and ask as usual:

- *"Use DBGuard to delete the inactive customers in shop."*
- *"Propose the pending migrations of this project for MyApp production, with DBGuard."*
- *"What does the orders table of shop look like?"*

The agent sends the change and waits. You decide in the app, and it then tells you what happened. An
agent in full automatic mode can still only propose. After five minutes the question expires, and
nothing is saved. Under **Settings** you can choose between 1 minute and an hour.

Each change has a risk level with its reasons. If data on production would be gone for good, you also
type the name of the database.

DBGuard can connect Claude Code, Codex, Cursor, VS Code, Claude Desktop, Devin, Antigravity with its CLI,
Gemini CLI, Kiro, OpenCode and Zed.

## Limits and private data

Under **Databases**, then **Limits**, for each database:

- **What it is for:** local, development, preview, staging or production. A database on another computer counts
  as production until you say otherwise.
- **Changes:** the most rows in one change, closed tables, no migrations that delete data, always a
  backup before rows or columns are deleted, always ask who you are, and the branches whose migrations
  belong here.
- **Reading:** off for each new database. If on, columns that look like secrets are hidden, you can add
  more, also with patterns such as `*email*`, and an agent gets at most 1,000 rows an hour unless you change it.

Turning a limit off asks who you are, if approvals do.

## Backups

DBGuard makes a backup before a migration that deletes data, unless you say that you have your own,
whenever you press **Back up now**, and by itself every day, week or 30 days if you choose that under
**Limits**. That happens only while the app is open.

It restores each one on the side and compares its structure and every value with the database, and only
then lists it. If somebody writes to the database meanwhile, only the rows can be counted, and the list
says so. If the backup fails, the change is not run. The newest five of each database are kept, and
another five from before a change; **Settings** changes that number. Restoring always makes a new
database and never overwrites one.

| Database | Backup |
|---|---|
| SQLite, PostgreSQL, MySQL, MariaDB | Up to the size chosen under **Settings**, encrypted on your computer |
| Supabase | The same, but only the `public` schema. Restore the exported file yourself |
| SQL Server | On the server's own disk, not encrypted |
| MongoDB, PlanetScale, Azure SQL | Not made here. Use the backups of the service |

They are made to get out of trouble, not to replace the backups of your service: the key is in this
computer's keychain, so without it they cannot be opened. Save one as a file with a passphrase to keep
it elsewhere. Any computer with `openssl` can open it.

## Protection

This screen lists what could go around DBGuard: approvals that do not ask who you are, other database
tools in an agent's settings, database passwords in a project's `.env` files, and deployments that run
migrations by themselves. It finds what it knows, and cannot prove that there is nothing else.

Add the folders of your projects, and choose the database of each one. DBGuard then warns when the branch
you are on does not belong to that production database.

## Migrations

Agents can also propose changes to the structure: new tables, columns, indexes and links, renames and
removals. Turn on **Agents can propose migrations** for the database first. It is off for each new one.

1. Let the agent develop against a local test database, with Prisma, Drizzle or Supabase as usual.
2. Then say: *"Use DBGuard to propose the pending migrations of this project for MyApp production."*
3. DBGuard reads the migration files itself, runs the ones that database does not have yet on a copy,
   and shows what is added, changed and removed, and how many values would be lost.
4. After you approve, they are recorded exactly as the tool does it. A later `prisma migrate deploy`
   or `drizzle-kit migrate`, for example on Vercel, finds nothing left to do.

A migration that only adds or renames can be undone, as long as nobody uses the new parts. One that
removes data cannot, so the app asks for a backup first. PostgreSQL, SQLite and SQL Server save a
migration completely or not at all. MySQL and MariaDB save each step right away: if one fails halfway,
the earlier ones stay, and DBGuard says which.

DBGuard warns if a migration file was edited after it ran, is missing, is older than the last one that
ran, or comes from another branch than `main` and is meant for production.

DBGuard does not sit inside your deployments. Let the build check instead of change:

```sh
npx prisma migrate status   # fails while a migration is waiting, so the deployment stops
```

Drizzle and Supabase have no such check here: take their migration command out of the build, and
approve in DBGuard before you deploy. A GitHub or Vercel account that has the production password can
still change that database without DBGuard.

## Keys

On Windows and Linux, use Ctrl where a Mac has ⌘.

| Keys | What |
|---|---|
| ⌘K | Find a screen, a change or an action |
| ⌘1 to ⌘6 | Open a screen |
| ⌘N | Add a database |
| ⌘F | Search the history |
| ⌘+ and ⌘− | Text size |
| ⌃⌘S, or Ctrl+B | Hide the sidebar |
| ⌘/ | List all keys |

Approve has none on purpose.

## Update

DBGuard looks for a new version once a day and shows it at the bottom of the sidebar. **Settings**, then
**Check for updates** looks at once. It then offers the download and shows the steps for your system. Your
databases, history and settings stay.

The new version has to take the place of the old one:

| System | How |
|---|---|
| macOS | Quit DBGuard, drag the new one into Applications and choose **Replace**. Then run `xattr -cr /Applications/DBGuard.app` once |
| Windows | Open the installer and choose **Do not uninstall**. It closes DBGuard and replaces it |
| Linux, deb or rpm | Quit DBGuard and install the package. It replaces the old version |
| Linux, AppImage | Quit DBGuard and put the new file in the place of the old one, under the same name |

Start your agents again afterwards, so that they use the new version too. Version 0.1.0 cannot look for new
versions yet: download the next one once from the [website](https://dbguard.mayur.app/#download).
