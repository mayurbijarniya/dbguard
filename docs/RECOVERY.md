# When something went wrong

## What a result means

| Shown | Real database | What to do |
|---|---|---|
| Failed, Conflict, Expired, Blocked | Unchanged | Read why, and let the agent send a new change |
| Unknown | The connection dropped while saving. It may or may not have changed | Open the change and press **Check the real rows** or **Check the real structure** |
| Partly saved | Some steps of a migration were saved. Only MySQL and MariaDB can do this | The change lists which. See below |
| Saved, but different | Every step was saved, but the result is not what the preview showed | Compare the structure with what you wanted. See below |

DBGuard never tries again by itself. Do not let the agent do it either.

## A migration stopped halfway

1. Pause the agents under **Settings**.
2. Read in the change which steps were saved. Nothing after them was run, and DBGuard did not record
   the migration as done.
3. Either finish it: write a new migration with only the missing steps and propose that. Or go back:
   restore the backup, as below.
4. With Prisma, `npx prisma migrate resolve` then records the old one as applied or rolled back.

## Go back to a backup

1. Under **Databases**, open **Backups** and press **Restore as a new database**. The real one is not
   touched. The app shows the name of the new one, which contains `restored_` and a number.
2. Look at it with your usual tool. Changes made after the backup are not in it.
3. Copy back the rows or the table you miss, or point your app at the restored database.

Without DBGuard, or for Supabase, save the backup as a file first, with the arrow next to it. If you gave
it a passphrase, this opens it on any computer:

```sh
openssl enc -d -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -in backup.enc -out file
```

Then:

```sh
pg_restore --dbname=NEW_DATABASE file      # PostgreSQL, Supabase
mysql NEW_DATABASE < file                  # MySQL, MariaDB
sqlite3 file                               # SQLite: the file is the database
```

## Undo is refused

Somebody changed the same rows, or used the new column or table, after the change. Undo would delete
that work, so DBGuard does not do it. The original rows are still shown in the change.

## DBGuard's own files were deleted

Open the app. It writes them again from `DBGuard Safety Copies` and tells you. If both folders are
gone, your databases are unharmed, but history, undo and backups are lost: add the databases again.

DBGuard keeps its key where your system keeps passwords: the Keychain on macOS, the Credential Manager on
Windows, and the keyring on Linux. If DBGuard's entry there is deleted, the encrypted rows and backups
cannot be opened any more. If the Keychain or keyring is only locked, DBGuard says so and does not start. Unlock it and open DBGuard again.

## The computer is lost or broken

Your databases are not on it, unless they were local. On a new computer, install DBGuard and add them again.
History, undo and the backups inside DBGuard need the old key. They come back only if you restore the
whole system with its stored passwords, on a Mac for example from Time Machine. So for data that matters:

- keep the backups of your database service turned on, and
- now and then save a DBGuard backup as a file with a passphrase, on another disk.

If the computer was stolen, change the passwords of your databases.

## Troubleshooting

| Problem | Try |
|---|---|
| The agent says DBGuard is not running | Open the app. It must be open while agents work |
| The agent does not know DBGuard | Connect it under **Agents**, then start the agent again |
| The agent goes around DBGuard | Look at **Protection**, and tell it to use DBGuard in its own instructions file |
| A preview needs a program | **Check** under **Databases** shows what to install |
| "Did not answer in 10 seconds" | Look for a VPN, a firewall, or a list of allowed addresses at your service |
| Not enough free space | A copy needs up to four times the size of the database, and 300 MB stay free |
| DBGuard could not check for leftover copies | The database or service could not be reached. DBGuard tries again every hour while it is open. Names of its copies contain `dbguard` |
| A preview takes long | The whole database is copied. **Stop** ends it. Nothing real is touched |
| macOS asks for the Keychain again | A new build looks like a new app. Allow it for DBGuard |
| *Ask who I am* cannot be turned on | It needs a login password on a Mac, Windows Hello on Windows, and polkit on Linux |
| "This database is … MB. Copies are limited" | Raise **Largest database to copy** under **Settings** |
