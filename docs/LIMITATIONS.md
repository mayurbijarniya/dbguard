# Limitations

- An agent that has the real password, or can open the SQLite file, can go around DBGuard. Keep real
  passwords only in DBGuard.
- An agent that runs commands as you can do whatever you can do. It can unlock and delete both
  folders. For data that matters, keep the normal backups of your database.
- Hidden columns and closed tables stop reading, not guessing. The number of rows that a change would
  touch is only shown to you if it names a hidden column, but an agent may learn from an error or a
  refusal that something exists.
- Row changes: one statement on one table at a time. Joins, tables with triggers and tables without a
  primary key are blocked. Key columns can only be changed in SQLite.
- Migrations: functions, triggers, permissions and settings are blocked, because they could do hidden
  work. Prisma needs the default schema, and Drizzle the folder layout with `meta/_journal.json`.
- MongoDB does not record links between collections. Describe them under Databases, and DBGuard shows
  which documents would point to nothing. Atlas Triggers are not previewed.
- A row change can affect up to 10,000 rows in one table. A migration has no such
  limit. Copies go up to 1 GB, and up to 50 GB if you raise that under **Settings**. Neon and PlanetScale
  copy any size. A preview may take two hours, and you can stop one at any time.
- Copies hold real data while they exist. They are deleted after each preview, or at the next start
  after a crash. Copies on Neon, PlanetScale, SQL Server and Azure stay with that service.

## Differences between systems

| | macOS | Linux | Windows |
|---|---|---|---|
| Ask who you are before each change | Touch ID or password | Password, through polkit | Windows Hello |
| Second copies of history and undo data | Locked against `rm` | Read-only, which `rm -f` ignores | Read-only |
| How a preview copy is reached | A socket in a private folder | The same | A port on this computer, with a new password each time |

Turn on **Ask who I am** under **Settings**. While it is off, a program that can press buttons on your
screen could also press **Approve**. Windows Hello must be set up for it, and a PIN is enough. The Linux
AppImage asks for an administrator's password, and the packages for your own.

## If an agent deletes DBGuard's files

- **The preview copy** is only a copy. If it disappears, that preview fails and your data is untouched.
- **History and original rows** are written twice: in DBGuard's folder, and in the folder with
  `Safety Copies` in its name next to it. **Settings** shows both. On a Mac the second one is locked
  against `rm`. If the first
  is deleted, even while DBGuard runs, it is written again and the app tells you.
- **Edited records** are noticed and never used. All rows are encrypted with a key from your keychain.
- **Under Agents** you can also forbid Claude Code to open these folders.

What to do after an accident is in [RECOVERY.md](RECOVERY.md).
