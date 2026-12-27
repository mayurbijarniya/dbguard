//! What DBGuard knows about each place a database can live. The screens, the
//! address reader and the connectors all use this one list.

use serde::Serialize;

use crate::{
    Error, Result,
    model::{Auth, DatabaseKind, Service, Target},
};
use DatabaseKind::{Mariadb, Mongodb, Mysql, Postgres, Sqlite, Sqlserver};

/// Who signed the server's certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Certificate {
    /// An authority that every computer trusts.
    Public,
    /// The service's own authority, which comes with DBGuard.
    Included,
    /// The user downloads a file from the service.
    File,
    /// A file from the service, for a certificate without a usable name.
    FileOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Gateway {
    Ssh,
    Aws,
    Google,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Local,
    Cloud,
    Hosted,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    pub group: Group,
    pub kinds: &'static [DatabaseKind],
    /// Ends of host names that belong to this service.
    pub hosts: &'static [&'static str],
    /// What an address looks like.
    pub example: &'static str,
    /// Where to find the address, step by step.
    pub steps: &'static [&'static str],
    pub docs: &'static str,
    pub certificate: Certificate,
    pub logins: &'static [Auth],
    pub gateways: &'static [Gateway],
    pub service: Service,
    /// What works differently here.
    pub note: &'static str,
}

const PASSWORD: &[Auth] = &[Auth::Password];
const SSH: &[Gateway] = &[Gateway::Ssh];

/// The common case. Each entry names only what differs.
const HOSTED: Provider = Provider {
    id: "",
    name: "",
    group: Group::Hosted,
    kinds: &[],
    hosts: &[],
    example: "",
    steps: &[],
    docs: "",
    certificate: Certificate::Public,
    logins: PASSWORD,
    gateways: &[],
    service: Service::None,
    note: "",
};

pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: "sqlite",
        name: "SQLite file",
        group: Group::Local,
        kinds: &[Sqlite],
        ..HOSTED
    },
    Provider {
        id: "local",
        name: "On this computer",
        group: Group::Local,
        kinds: &[Postgres, Mysql, Mariadb, Mongodb, Sqlserver],
        example: "postgresql://postgres@localhost:5432/shop",
        steps: &[
            "Use the same address as your project does. It is often in a file called .env.",
            "Docker works too: use localhost and the port that the container publishes.",
        ],
        ..HOSTED
    },
    Provider {
        id: "server",
        name: "Another server",
        group: Group::Local,
        kinds: &[Postgres, Mysql, Mariadb, Mongodb, Sqlserver],
        example: "postgresql://user:password@db.example.com:5432/shop",
        steps: &[
            "Ask whoever runs the server for the address, user and password.",
            "If only an SSH server can reach the database, choose SSH under Connection.",
        ],
        gateways: SSH,
        ..HOSTED
    },
    Provider {
        id: "aws",
        name: "AWS RDS and Aurora",
        group: Group::Cloud,
        kinds: &[Postgres, Mysql, Mariadb, Sqlserver],
        hosts: &[
            ".rds.amazonaws.com",
            ".rds.cn-north-1.amazonaws.com.cn",
            ".rds.cn-northwest-1.amazonaws.com.cn",
        ],
        example: "postgresql://postgres:password@shop.abc123.us-east-1.rds.amazonaws.com:5432/shop",
        steps: &[
            "In the AWS console, open RDS, then Databases, and choose your database.",
            "Copy the endpoint and port from Connectivity & security. For Aurora, use the writer endpoint.",
            "If it is not publicly accessible, choose Session Manager or SSH under Connection.",
        ],
        docs: "https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/CHAP_CommonTasks.Connect.html",
        certificate: Certificate::Included,
        logins: &[Auth::Password, Auth::Aws],
        gateways: &[Gateway::Aws, Gateway::Ssh],
        note: "Previews do not work for SQL Server on RDS, because it can only be backed up to S3.",
        ..HOSTED
    },
    Provider {
        id: "documentdb",
        name: "AWS DocumentDB",
        group: Group::Cloud,
        kinds: &[Mongodb],
        hosts: &[
            ".docdb.amazonaws.com",
            ".docdb.cn-north-1.amazonaws.com.cn",
            ".docdb.cn-northwest-1.amazonaws.com.cn",
        ],
        example: "mongodb://user:password@shop.cluster-abc123.us-east-1.docdb.amazonaws.com:27017/shop",
        steps: &[
            "In the AWS console, open Amazon DocumentDB, then Clusters, and copy the cluster endpoint.",
            "DocumentDB is only reachable from inside its network. Choose Session Manager or SSH under Connection.",
        ],
        docs: "https://docs.aws.amazon.com/documentdb/latest/developerguide/connect-from-outside-a-vpc.html",
        certificate: Certificate::Included,
        gateways: &[Gateway::Aws, Gateway::Ssh],
        note: "Needs engine version 4.0 or newer, because undo depends on transactions.",
        ..HOSTED
    },
    Provider {
        id: "google",
        name: "Google Cloud SQL",
        group: Group::Cloud,
        kinds: &[Postgres, Mysql, Sqlserver],
        hosts: &[".sql.goog"],
        example: "postgresql://postgres:password@34.10.20.30:5432/shop",
        steps: &[
            "In the Google Cloud console, open SQL and choose your instance.",
            "Easiest: copy the connection name (project:region:instance) and choose Google's proxy under Connection.",
            "Or use the public IP address, and download server-ca.pem from Connections, Security.",
        ],
        docs: "https://cloud.google.com/sql/docs/postgres/connect-auth-proxy",
        certificate: Certificate::FileOnly,
        logins: &[Auth::Password, Auth::Google],
        gateways: &[Gateway::Google, Gateway::Ssh],
        note: "This also covers Firebase SQL Connect. Previews do not work for SQL Server on Cloud SQL.",
        ..HOSTED
    },
    Provider {
        id: "alloydb",
        name: "Google AlloyDB",
        group: Group::Cloud,
        kinds: &[Postgres],
        example: "projects/my-project/locations/us-central1/clusters/shop/instances/primary",
        steps: &[
            "In the Google Cloud console, open AlloyDB and choose your cluster.",
            "Copy the connection URI of the primary instance and choose Google's proxy under Connection.",
        ],
        docs: "https://cloud.google.com/alloydb/docs/auth-proxy/connect",
        certificate: Certificate::FileOnly,
        logins: &[Auth::Password, Auth::Google],
        gateways: &[Gateway::Google, Gateway::Ssh],
        ..HOSTED
    },
    Provider {
        id: "azure",
        name: "Azure Database",
        group: Group::Cloud,
        kinds: &[Postgres, Mysql],
        hosts: &[".postgres.database.azure.com", ".mysql.database.azure.com"],
        example: "postgresql://admin:password@shop.postgres.database.azure.com:5432/shop",
        steps: &[
            "In the Azure portal, open your flexible server and copy the server name from Overview.",
            "Under Networking, allow this computer's IP address.",
        ],
        docs: "https://learn.microsoft.com/azure/postgresql/connectivity/connect-python",
        logins: &[Auth::Password, Auth::Azure],
        gateways: SSH,
        ..HOSTED
    },
    Provider {
        id: "azuresql",
        name: "Azure SQL",
        group: Group::Cloud,
        kinds: &[Sqlserver],
        hosts: &[
            ".database.windows.net",
            ".database.usgovcloudapi.net",
            ".database.chinacloudapi.cn",
        ],
        example: "sqlserver://admin:password@shop.database.windows.net:1433/shop",
        steps: &[
            "In the Azure portal, open your SQL database and copy the server name from Overview.",
            "Under the server's Networking, allow this computer's IP address.",
        ],
        docs: "https://learn.microsoft.com/azure/azure-sql/database/connect-query-content-reference-guide",
        logins: &[Auth::Password, Auth::Azure],
        note: "Each preview makes a short-lived copy on your server, which Azure bills by the hour. \
               The user must be allowed to create databases. Free databases cannot be copied.",
        ..HOSTED
    },
    Provider {
        id: "azuremongo",
        name: "Azure DocumentDB",
        group: Group::Cloud,
        kinds: &[Mongodb],
        hosts: &[".mongocluster.cosmos.azure.com"],
        example: "mongodb+srv://user:password@shop.mongocluster.cosmos.azure.com/shop",
        steps: &[
            "In the Azure portal, open your cluster and copy the string under Connection strings.",
            "Under Networking, allow this computer's IP address.",
        ],
        docs: "https://learn.microsoft.com/azure/documentdb/how-to-connect-mongo-shell",
        note: "Formerly Cosmos DB for MongoDB vCore. The request-unit kind of Cosmos DB does not work.",
        ..HOSTED
    },
    Provider {
        id: "supabase",
        name: "Supabase",
        kinds: &[Postgres],
        hosts: &[".supabase.com", ".supabase.co"],
        example: "postgresql://postgres.abcdefgh:password@aws-0-us-east-1.pooler.supabase.com:5432/postgres",
        steps: &[
            "Open your project in Supabase and press Connect at the top.",
            "Choose Session pooler and copy the address. Its port is 5432.",
            "Put your database password in place of [YOUR-PASSWORD].",
        ],
        docs: "https://supabase.com/docs/guides/database/connecting-to-postgres",
        certificate: Certificate::Included,
        service: Service::Supabase,
        ..HOSTED
    },
    Provider {
        id: "neon",
        name: "Neon",
        kinds: &[Postgres],
        hosts: &[".neon.tech", ".neon.build"],
        example: "postgresql://owner:password@ep-cool-name-123456.us-east-2.aws.neon.tech/neondb",
        steps: &[
            "Open your project in Neon and press Connect.",
            "Turn off Connection pooling, then copy the address.",
            "Under Account settings, API keys, make a key. DBGuard uses it to make and delete the preview branch.",
        ],
        docs: "https://neon.com/docs/connect/connect-from-any-app",
        service: Service::Neon,
        note: "Previews run on a short-lived Neon branch instead of on this computer.",
        ..HOSTED
    },
    Provider {
        id: "atlas",
        name: "MongoDB Atlas",
        kinds: &[Mongodb],
        hosts: &[".mongodb.net", ".mongodbgov.net"],
        example: "mongodb+srv://user:password@cluster0.abc12.mongodb.net/shop",
        steps: &[
            "In Atlas, press Connect on your cluster, choose Drivers and copy the address.",
            "Put the name of your database after the last slash.",
            "Under Network Access, allow this computer's IP address.",
        ],
        docs: "https://www.mongodb.com/docs/atlas/driver-connection/",
        ..HOSTED
    },
    Provider {
        id: "planetscale",
        name: "PlanetScale",
        kinds: &[Mysql, Postgres],
        hosts: &[".psdb.cloud"],
        example: "mysql://user:pscale_pw_...@aws.connect.psdb.cloud/shop",
        steps: &[
            "Open your database in PlanetScale, press Connect and create a password.",
            "For MySQL, also make a service token that may create and delete branches and read backups.",
        ],
        docs: "https://planetscale.com/docs/vitess/connecting/connection-strings",
        service: Service::Planetscale,
        note: "For MySQL, previews run on a branch made from the newest backup.",
        ..HOSTED
    },
    Provider {
        id: "railway",
        name: "Railway",
        kinds: &[Postgres, Mysql, Mongodb],
        hosts: &[".proxy.rlwy.net", ".up.railway.app"],
        example: "postgresql://postgres:password@name.proxy.rlwy.net:12345/railway",
        steps: &[
            "Open the database service in Railway, then Variables, and copy DATABASE_PUBLIC_URL.",
            "Railway makes its own certificate. Save it as a file and choose it here.",
        ],
        docs: "https://docs.railway.com/guides/postgresql",
        certificate: Certificate::FileOnly,
        ..HOSTED
    },
    Provider {
        id: "render",
        name: "Render",
        kinds: &[Postgres],
        hosts: &["-postgres.render.com"],
        example: "postgresql://user:password@dpg-abc123-a.oregon-postgres.render.com/shop",
        steps: &["Open the database in Render, press Connect, choose External and copy the URL."],
        docs: "https://render.com/docs/postgresql-creating-connecting",
        ..HOSTED
    },
    Provider {
        id: "digitalocean",
        name: "DigitalOcean",
        kinds: &[Postgres, Mysql, Mongodb],
        hosts: &[".db.ondigitalocean.com", ".mongo.ondigitalocean.com"],
        example: "postgresql://doadmin:password@db-shop-do-user-1.db.ondigitalocean.com:25060/defaultdb",
        steps: &[
            "Open the database cluster and copy the connection string under Connection details.",
            "Press Download CA certificate and choose that file here.",
            "Under Network Access, add this computer's IP address.",
        ],
        docs: "https://docs.digitalocean.com/products/databases/postgresql/how-to/connect/",
        certificate: Certificate::File,
        ..HOSTED
    },
    Provider {
        id: "aiven",
        name: "Aiven",
        kinds: &[Postgres, Mysql],
        hosts: &[".aivencloud.com"],
        example: "postgresql://avnadmin:password@shop-me.a.aivencloud.com:12345/defaultdb",
        steps: &[
            "Open the service in Aiven and copy the Service URI from Overview.",
            "Download the CA certificate from the same page and choose that file here.",
        ],
        docs: "https://aiven.io/docs/products/postgresql/howto/connect-psql",
        certificate: Certificate::File,
        ..HOSTED
    },
    Provider {
        id: "heroku",
        name: "Heroku Postgres",
        kinds: &[Postgres],
        example: "postgresql://user:password@host.us-east-1.rds.amazonaws.com:5432/name",
        steps: &["Run: heroku config:get DATABASE_URL, and paste the result here."],
        docs: "https://devcenter.heroku.com/articles/connecting-heroku-postgres",
        certificate: Certificate::Included,
        note: "Heroku can change the password at any time. If it stops working, edit the login here. \
               Do not use the address of a connection pool.",
        ..HOSTED
    },
    Provider {
        id: "prisma",
        name: "Prisma Postgres",
        kinds: &[Postgres],
        hosts: &["db.prisma.io"],
        example: "postgres://user:password@db.prisma.io:5432/postgres",
        steps: &["Open the database in the Prisma console and copy the direct connection string."],
        docs: "https://www.prisma.io/docs/postgres/database/direct-connections",
        ..HOSTED
    },
    Provider {
        id: "tiger",
        name: "Tiger Cloud (Timescale)",
        kinds: &[Postgres],
        hosts: &[".tsdb.cloud.timescale.com"],
        example: "postgresql://tsdbadmin:password@abc.xyz.tsdb.cloud.timescale.com:34567/tsdb",
        steps: &["Open the service in the Tiger console and copy the service URL."],
        docs: "https://docs.tigerdata.com/integrations/latest/find-connection-details/",
        note: "A preview needs every extension of your database on this computer. Databases that use \
               TimescaleDB itself therefore cannot be previewed yet.",
        ..HOSTED
    },
    Provider {
        id: "crunchy",
        name: "Crunchy Bridge",
        kinds: &[Postgres],
        hosts: &[".db.postgresbridge.com"],
        example: "postgresql://application:password@p.abc123.db.postgresbridge.com:5432/postgres",
        steps: &[
            "Open the cluster in Crunchy Bridge and copy the address under Connection.",
            "Download your team's certificate from the team settings and choose that file here.",
        ],
        docs: "https://docs.crunchybridge.com/how-to/tls",
        certificate: Certificate::File,
        ..HOSTED
    },
    Provider {
        id: "ibm",
        name: "IBM Cloud Databases",
        kinds: &[Postgres, Mysql, Mongodb],
        hosts: &[".databases.appdomain.cloud"],
        example: "postgresql://user:password@abc.databases.appdomain.cloud:31234/ibmclouddb",
        steps: &[
            "Open the deployment, then Overview, Endpoints, and copy the public endpoint.",
            "Download the TLS certificate from the same place and choose that file here.",
        ],
        docs: "https://cloud.ibm.com/docs/databases-for-postgresql",
        certificate: Certificate::File,
        ..HOSTED
    },
];

/// Asked for often, but not possible to protect honestly. Each has its reason.
pub const UNSUPPORTED: &[(&str, &str)] = &[
    (
        "CockroachDB",
        "It cannot give DBGuard the data for a preview copy.",
    ),
    (
        "YugabyteDB",
        "It cannot be copied into a normal PostgreSQL server.",
    ),
    (
        "TiDB",
        "It behaves differently from MySQL, so a preview could be wrong.",
    ),
    (
        "Amazon Redshift",
        "It does not check links between tables, so a preview would be wrong.",
    ),
    (
        "Amazon Aurora DSQL",
        "It has no links between tables and no row locks that DBGuard relies on.",
    ),
    (
        "Cosmos DB (request units)",
        "It has no transactions across documents that would allow undo.",
    ),
    (
        "Turso",
        "It ends a transaction after five seconds, too soon to check a change.",
    ),
    (
        "Cloudflare D1",
        "It cannot run a change, look at it and then decide.",
    ),
    (
        "Firestore and DynamoDB",
        "They have no way to run a change and hold it until it is checked.",
    ),
    (
        "Redis",
        "It has no way to take back a change that was already run.",
    ),
    (
        "Oracle and Snowflake",
        "There is no connector for them yet.",
    ),
];

/// The service that a host belongs to.
pub fn of(kind: DatabaseKind, host: &str) -> Option<&'static Provider> {
    let host = host.trim_end_matches('.').to_lowercase();
    PROVIDERS.iter().find(|p| {
        p.kinds.contains(&kind)
            && host
                .split(',')
                .map(|h| h.trim().split(':').next().unwrap_or(h))
                .all(|h| p.hosts.iter().any(|end| h.ends_with(end)))
    })
}

/// Refuses addresses that connect but cannot work safely, with what to use
/// instead. A transaction pooler hands every transaction to another session,
/// so DBGuard's settings and locks would be lost.
pub fn check(kind: DatabaseKind, target: &Target) -> Result<()> {
    let refuse = |why: &str| Err(Error::Blocked(why.to_owned()));
    let host = target.real_host().to_lowercase();
    let first = host.split('.').next().unwrap_or("");
    let ends = |end: &str| host.ends_with(end);
    let port = target.port;
    if kind == Mongodb && ends(".mongo.cosmos.azure.com") {
        return refuse(
            "This is the request-unit kind of Cosmos DB. It has no transactions across \
             documents, so DBGuard could not undo a change there.",
        );
    }
    if kind != Postgres {
        return Ok(());
    }
    if ends(".redshift.amazonaws.com") || ends(".redshift-serverless.amazonaws.com") {
        return refuse(
            "This is Amazon Redshift. It does not check links between tables, so a preview \
             would be wrong.",
        );
    }
    if host.contains(".dsql.") {
        return refuse("This is Amazon Aurora DSQL, which DBGuard does not support.");
    }
    if (ends(".supabase.com") || ends(".supabase.co")) && port == 6543 {
        return refuse(
            "Port 6543 is Supabase's transaction pooler, which cannot be used here. In \
             Supabase, open Connect and use the Session pooler on port 5432.",
        );
    }
    if (ends(".neon.tech") || ends(".neon.build")) && first.ends_with("-pooler") {
        return refuse(
            "This is Neon's pooled address. In Neon, open Connect, turn off Connection \
             pooling, and use that address.",
        );
    }
    let pooled = (ends(".render.com") && port == 6432)
        || (ends(".psdb.cloud") && port == 6432)
        || (ends(".db.ondigitalocean.com") && port == 25061)
        || (ends(".db.postgresbridge.com") && port == 5431)
        || (ends(".postgres.database.azure.com") && port == 6432)
        || host == "pooled.db.prisma.io"
        || target.database == "tsdb_transaction";
    if pooled {
        return refuse(
            "This is the address of a connection pooler, which cannot be used here. Use the \
             direct address of the database instead.",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(host: &str, port: u16) -> Target {
        Target {
            host: host.into(),
            port,
            ..Target::default()
        }
    }

    #[test]
    fn finds_the_service_of_a_host() {
        let id = |kind, host: &str| of(kind, host).map(|p| p.id);
        assert_eq!(
            id(Postgres, "x.abc.eu-west-1.rds.amazonaws.com"),
            Some("aws")
        );
        assert_eq!(id(Postgres, "DB.abc.supabase.co"), Some("supabase"));
        assert_eq!(
            id(Mongodb, "a.x.mongodb.net:27017,b.x.mongodb.net"),
            Some("atlas")
        );
        assert_eq!(id(Sqlserver, "shop.database.windows.net"), Some("azuresql"));
        // Someone else's host that only contains the name.
        assert_eq!(id(Postgres, "supabase.co.evil.example"), None);
        assert_eq!(id(Postgres, "evilsupabase.co"), None);
        assert_eq!(id(Mysql, "db.abc.supabase.co"), None);
        assert_eq!(id(Postgres, ""), None);
    }

    #[test]
    fn refuses_poolers_and_look_alikes() {
        for (host, port) in [
            ("aws-0-eu.pooler.supabase.com", 6543),
            ("ep-cool-1-pooler.us-east-2.aws.neon.tech", 5432),
            ("x.db.ondigitalocean.com", 25061),
            ("pooled.db.prisma.io", 5432),
            ("x.abc.us-east-1.redshift.amazonaws.com", 5439),
            ("abc.dsql.us-east-1.on.aws", 5432),
        ] {
            assert!(check(Postgres, &at(host, port)).is_err(), "{host}");
        }
        assert!(check(Postgres, &at("aws-0-eu.pooler.supabase.com", 5432)).is_ok());
        assert!(check(Mysql, &at("x.db.ondigitalocean.com", 25061)).is_ok());
        assert!(check(Mongodb, &at("x.mongo.cosmos.azure.com", 10255)).is_err());
    }

    #[test]
    fn every_entry_is_complete() {
        for p in PROVIDERS {
            assert!(!p.kinds.is_empty() && !p.name.is_empty(), "{}", p.id);
            if p.group != Group::Local {
                assert!(p.docs.starts_with("https://"), "{}", p.id);
                assert!(!p.steps.is_empty() && !p.example.is_empty(), "{}", p.id);
            }
            assert_eq!(PROVIDERS.iter().filter(|o| o.id == p.id).count(), 1);
        }
    }
}
