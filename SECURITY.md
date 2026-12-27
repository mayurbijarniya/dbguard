# Security

## What DBGuard protects against

An AI agent that makes a mistake, or is misled by text it reads, while it works through DBGuard. It
can propose, and cannot approve, undo, change a limit, or see an address or a password.

- **Approvals** happen only in the app. With *Ask who I am* on, the system asks for Touch ID or your
  password on a Mac, for Windows Hello on Windows, and for your password on Linux. The same question protects undo, restore, export, deleting backups, clearing history,
  loosening a limit, and changing the address of a database.
- **The preview** and the real change are measured by the same code. If they differ, a transaction is
  rolled back. Where that is not possible, the app says what was saved.
- **Passwords and keys** are in the keychain of your system. They are not in DBGuard's files, its logs, or the
  command line of a program it starts.
- **Rows and backups** kept on your computer are encrypted with a key from the keychain. Each record is
  checked, so an edited one is not used.
- **Files saved with a passphrase** use AES-256 with a key from PBKDF2 (SHA-256, 600,000 rounds), so that
  `openssl` can open them. That format hides the content but does not prove that nobody edited it.
- **Connections** to other computers use TLS and check the certificate. You can turn this off for a
  server of your own, and the Protection screen then warns you.

## What it does not protect against

- A program that runs as you and is out to harm you. It can do whatever you can.
- An agent that has another way in: the real password, the database file, or another database tool.
  The **Protection** screen looks for these.
- A deployment, a colleague or a service that changes the database without DBGuard.
- A mistake in what you approve. The preview shows the effect, not whether it is a good idea.
- While a copy or a backup is being made, the data is unencrypted on your disk for a short time,
  readable by your user only. Disk encryption, such as FileVault or BitLocker, protects it if the computer is lost.
- While *Ask who I am* is off, a program that can press buttons on your screen: it could press **Approve**.
- The agent may be told to try again and again until you approve without looking. Read each one, pause the
  agents, or lower the number of rows a change may touch.

Nobody outside the project has reviewed DBGuard. Use a test database first.

## Report a problem

Please do not open a public issue for a security problem. Use *Report a vulnerability* under
*Security* in the GitHub repository, if it is turned on, or write to the owner of the repository. Say
which version you use and how to repeat it, with made-up data.
