# Changelog

## 0.1.1

- DBGuard looks for a new version once a day and shows how to replace the old one. It asks GitHub for the
  newest number and sends nothing about you. You can turn it off, and also look by hand under **Settings**.
- Windows: an update also replaces the program that agents use while an agent has it open.
- MySQL: the private copy now follows links in the same way as the real server. Before, a preview could
  be wrong for servers that use the older way, and approving it was then refused.
- MySQL: a warning when the server itself will leave linked rows behind.
- SQL Server: previews no longer fail when one step takes longer than 30 seconds.
- After a crash in the first seconds of a preview, no program for MySQL or MariaDB keeps running.
- [Benchmarks](https://github.com/mayurbijarniya/dbguard/blob/main/docs/BENCHMARKS.md) that anyone can repeat.

## 0.1.0

The first version.

### Changes and approvals

- Previews on a private copy for SQLite, PostgreSQL, MySQL, MariaDB, MongoDB and SQL Server, with every
  row that differs, also in linked tables.
- Approval only in the app, with Touch ID or the password if wanted. Saved only if the real effect
  equals the preview.
- Undo for row changes, and for migrations that only add or rename.
- Migrations from Prisma, Drizzle, Supabase or plain SQL, recorded as the tools do it.
- A risk level with its reasons. Data on production that cannot come back needs the database's name typed.
- Every row of a preview can be paged, filtered and searched, also side by side.
- After a bad end, the app says what to do, and offers details without data for a bug report.

### Backups

- Encrypted, restored once, and compared value by value before they count.
- By hand, before a change, or by themselves every day, week or 30 days.
- "Insist on a backup" covers deleted rows as well as migrations.
- Saved as a file with a passphrase, or without encryption after a warning.

### Protection

- Limits for each database: environment, rows, closed tables, private columns with patterns such as
  `*email*`, reads in an hour, branches for migrations.
- The Protection screen looks for ways around DBGuard in agents and projects, and links each project
  to its database.
- DBGuard's own files are kept twice, encrypted, and checked for edits.
- A look at the free space before each copy, and a limit for its size between 1 and 50 GB.

### On the Mac

- A full menu: File, Edit, View, Agents, Window and Help, with a shortcut for nearly everything.
- Text size, a sidebar that hides, the number of waiting changes on the Dock, and a window that opens
  where it was.
- The logo of each agent and service.

### Windows and Linux

- The same app, with that system's own window, shortcuts, tray icon, password store and settings folders.
- Where private sockets do not exist, a preview server listens only on this computer, with a new random
  password each time.
- A second start shows the open window.
- *Ask who I am* uses Windows Hello on Windows, and polkit on Linux.
- Databases behind a tunnel or with a client certificate also work on Windows.
- The Linux AppImage gives agents a program that stays in one place, and keeps its own libraries away from
  the database programs that it starts.
