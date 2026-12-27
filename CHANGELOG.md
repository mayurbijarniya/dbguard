# Changelog

## 0.1.0

The first version. What was tested on which system is in the README.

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

### Fixed while testing

- MySQL and MariaDB: a new table in a preview could get another sorting of text than in the real database,
  so the saved migration looked different from its preview. A copy now takes the sorting over.
- Linux: no MySQL preview could start with Ubuntu's package, and MariaDB was taken for MySQL when only
  MariaDB was installed.
- Supabase: undo was never offered for a change of the structure, because the copy lacks Supabase's own
  schemas. A change to those schemas is now refused with the real reason. The whole safety list passed on a
  real project.
- Neon: with a personal API key, the project is now found without its ID. The whole safety list passed on
  a real Neon project (`tests/online_live.rs`).
- A database with thousands of columns was sent to agents in one answer that they could not read. They now
  get the list of tables first, and ask for the ones they need.
- A stopped PostgreSQL preview could leave a piece of shared memory behind. After about 30 of them, no
  preview could start until the Mac was restarted.
- Undo was refused in PostgreSQL when the deleted rows of several tables pointed to each other in a circle.
- Editing a database's address did not ask who you are.
- Database servers listed in the new settings layout of OpenCode 2 were missed by the Protection screen.
- Closing DBGuard started the hourly count of rows again.
