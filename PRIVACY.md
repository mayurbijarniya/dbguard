# Privacy

DBGuard runs on your computer. It has no account and no server of its own. It does not count how you use
it or send reports.

## What it connects to

- The databases you add, and the SSH, AWS, Google or Microsoft programs you choose to reach them with.
- Neon and PlanetScale, with the key you enter, to make the copies for previews there.
- GitHub, once a day and when you press **Check for updates**, to read the number of the newest version.
  The request says "DBGuard" and nothing else: not your version, and nothing about you or your data. Like
  every website, GitHub sees your internet address. Turn it off under **Settings**, *Look for a new version
  every day*. A download starts only when you press the button, in your browser.

## What stays on your computer

| What | Where | Until |
|---|---|---|
| Passwords and keys | macOS Keychain, Windows Credential Manager, or Secret Service on Linux | You remove the database |
| Statements, results and original rows | The data folder, rows encrypted | *Keep history* under Settings, or *Clear history* |
| A second copy of undo data and the list of databases | `Safety Copies` next to it, encrypted | The same |
| Backups | In `Safety Copies`, encrypted | You delete them, or enough newer ones exist (*Backups to keep* under Settings) |
| Copies for previews | In the data folder | The preview ends, or the next start after a crash |

The data folder is `~/Library/Application Support/DBGuard` on macOS, `~/.local/share/dbguard` on Linux and
`%LOCALAPPDATA%\DBGuard` on Windows. The second copies are beside it, under the same name with
`Safety Copies` after it.

Copies on Neon, PlanetScale, SQL Server and Azure SQL stay with that service or server, and DBGuard
deletes them in the same way. A backup on SQL Server is a file on that server. When you delete it,
DBGuard writes an empty backup over it, because SQL Server offers no safe way to remove the file.

## What an agent gets

Your agent sends what it receives to the company that runs its model. From DBGuard it receives the
names of your databases, tables and columns, what each database is for, its limits, and the effect of
its changes as numbers. It receives rows only if you turn on *Agents can read rows*, without the
columns you hide, and up to the hourly limit.

## Remove everything

On a Mac, disconnect the agents in the app, quit it, and run `scripts/uninstall.sh`. It deletes the app, both
folders and the passwords in the Keychain, after it has shown you the list and you typed *delete*.

By hand: remove each database in the app, which also deletes its password, then quit and delete the app
and the two folders. On a Mac, the files in the second one are locked:
`chflags -R nouchg ~/Library/Application\ Support/DBGuard\ Safety\ Copies` unlocks them.

A backup that you saved as a file stays where you put it. With a passphrase it is encrypted. Without one,
anybody who finds the file can read it, also the columns that agents never see.
