//! Connects to real services with a made-up login, once each. Getting as far as
//! "wrong login" proves that the address, the encryption and the certificate
//! check work. Run by hand: `cargo test --test live_tls -- --ignored --nocapture`

mod common;

use common::shop::{connection, engine, login};
use dbguard_connectors::branches::Apis;
use dbguard_core::model::{DatabaseKind, Target};
use tempfile::TempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the internet"]
async fn real_certificates_are_accepted() {
    let dir = TempDir::new().unwrap();
    let engine = engine(&dir, Apis::default());
    let (pg, my) = (DatabaseKind::Postgres, DatabaseKind::Mysql);
    let mut bad = Vec::new();
    for (kind, host, port, user) in [
        (
            pg,
            "aws-0-us-east-1.pooler.supabase.com",
            5432,
            "postgres.abcdefghijklmnopqrst",
        ),
        (
            pg,
            "ep-made-up-name-123456.us-east-2.aws.neon.tech",
            5432,
            "nobody",
        ),
        (pg, "db.prisma.io", 5432, "nobody"),
        (my, "aws.connect.psdb.cloud", 3306, "nobody"),
    ] {
        let target = Target {
            host: host.into(),
            port,
            user: user.into(),
            database: "postgres".into(),
            tls: true,
            ..Target::default()
        };
        let add = engine.add_connection(connection(kind, target), login(Some("made-up"), None));
        let why = add.await.err().unwrap().to_string();
        println!("{host}: {why}");
        let tls = [
            "certificate",
            "Issuer",
            "tls",
            "TLS",
            "handshake",
            "lookup",
            "refused",
            "timed out",
        ];
        if tls.iter().any(|word| why.contains(word)) {
            bad.push(host);
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
