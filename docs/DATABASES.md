# Databases

## What was tested

"Tested" means the whole safety list ran on a real server: preview, reject, approve once, undo,
newer edits, blocked statements, migrations (not in MongoDB) and clean-up after a crash.

| Database | State |
|---|---|
| SQLite 3, PostgreSQL 18.7, MySQL 26.10, MariaDB 13.1, MongoDB 9.0 | Tested |
| SQL Server | Tested on Azure SQL Edge 15, a small SQL Server 2019 |
| Prisma 6.19, Drizzle 0.45 | The real tools accept what DBGuard records |
| On Linux: PostgreSQL 16, MySQL 8.0, MariaDB 10.11 | Tested |
| Other versions of these | Not tested |
| Neon | Tested on a real project with PostgreSQL 18.7. A preview took about 4 seconds |
| Supabase | Tested on a real project with PostgreSQL 17.12. A preview took about 4 seconds |
| PlanetScale | Built from its documentation. Tested only with an imitation of the service |
| Other services in the list below | Built from their documentation. **Never run with a real account** |

Use a test project first for every online service.

| Service | Databases | Ways in |
|---|---|---|
| AWS RDS and Aurora | PostgreSQL, MySQL, MariaDB, SQL Server | Direct, Session Manager, SSH, IAM login |
| AWS DocumentDB | MongoDB | Direct, Session Manager, SSH |
| Google Cloud SQL, AlloyDB | PostgreSQL, MySQL, SQL Server | Direct, Google's own proxy, SSH, IAM login |
| Azure Database | PostgreSQL, MySQL | Direct, SSH, Microsoft Entra login |
| Azure SQL | SQL Server | Direct, Microsoft Entra login |
| Azure DocumentDB | MongoDB | Direct |
| Supabase, Neon, PlanetScale, MongoDB Atlas | Their own | Direct |
| Railway, Render, DigitalOcean, Aiven, Heroku, Prisma, Tiger Cloud, Crunchy Bridge, IBM Cloud | Depends on the service | Direct |

The app explains per service where to find the address, and says which kinds cannot be supported and why.

## What previews need

The app checks this when you add a database, and shows the command to run.

| Database | macOS | Linux | Windows |
|---|---|---|---|
| SQLite | Nothing | Nothing | Nothing |
| PostgreSQL, Supabase and similar | `brew install postgresql@18` | `sudo apt install postgresql` | `winget install PostgreSQL.PostgreSQL.18` |
| MySQL | `brew install mysql` | `sudo apt install mysql-server`, or [MySQL's own packages](https://dev.mysql.com/doc/refman/en/linux-installation.html) | `winget install Oracle.MySQL` |
| MariaDB | `brew install mariadb` | `sudo apt install mariadb-server` | `winget install MariaDB.Server` |
| MongoDB, Atlas | `brew tap mongodb/brew && brew trust mongodb/brew && brew install mongodb-community` | [MongoDB's own packages](https://www.mongodb.com/docs/manual/administration/install-on-linux/) | `winget install MongoDB.Server` |

PostgreSQL's programs must be at least as new as your database.

| Service | Have ready |
|---|---|
| MongoDB, Atlas | The database must be a replica set |
| Neon | An API key, and the address without connection pooling |
| Supabase | The address of the session pooler, with port 5432 |
| PlanetScale | Organization, API token, and at least one finished backup. The preview uses that backup |
| SQL Server | A login that may back up and create databases. The copy is made on the same server |
| Azure SQL | A login that may create databases. The copy is on the same server and may cost money |

An SSH tunnel uses your computer's own `ssh`, so `ssh name@server` must already work without a question.
