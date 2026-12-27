//! A private database that only an SSH server can reach, and that asks for
//! encryption with its own certificate authority. Uses the system's own `sshd`.

#![cfg(unix)]

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

use common::network::{Running, certificate, folder_of, free_port, run, wait_for};
use common::shop::{connection, engine, login, propose};
use dbguard_connectors::branches::Apis;
use dbguard_core::model::{DatabaseKind, Status, Target};
use tempfile::TempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn works_through_a_tunnel_and_closes_it() {
    let folder = TempDir::with_prefix_in("dbguard-test-", "/tmp").unwrap();
    let at = folder.path();
    let bin = folder_of("initdb");

    // A certificate authority, and a certificate for the name `localhost` only.
    certificate(at, "db", "DNS:localhost");

    // The database accepts only encrypted connections with a password.
    fs::write(at.join("password"), "pw-123").unwrap();
    run(
        bin.join("initdb"),
        &[
            "-D",
            "data",
            "-U",
            "postgres",
            "--pwfile=password",
            "-A",
            "scram-sha-256",
            "--no-sync",
        ],
        at,
    );
    fs::write(
        at.join("data/pg_hba.conf"),
        "hostssl all all 127.0.0.1/32 scram-sha-256\n",
    )
    .unwrap();
    for name in ["db.pem", "db.key"] {
        fs::copy(at.join(name), at.join("data").join(name)).unwrap();
        fs::set_permissions(
            at.join("data").join(name),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let db_port = free_port();
    let _database = Running(
        Command::new(bin.join("postgres"))
            .args([
                "-D",
                "data",
                "-c",
                "listen_addresses=127.0.0.1",
                "-c",
                "unix_socket_directories=",
            ])
            .args([
                "-c",
                "ssl=on",
                "-c",
                "ssl_cert_file=db.pem",
                "-c",
                "ssl_key_file=db.key",
            ])
            .args(["-p", &db_port.to_string()])
            .current_dir(at)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for(db_port);

    // An SSH server for this user. Its files are all inside the test's folder.
    for key in ["host", "mine"] {
        run(
            "ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-f", key],
            at,
        );
    }
    let ssh_port = free_port();
    let path = |name: &str| at.join(name).display().to_string();
    let settings = format!(
        "Port {ssh_port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\n\
         StrictModes no\nUsePAM no\nPasswordAuthentication no\nPidFile none\n",
        path("host"),
        path("mine.pub")
    );
    fs::write(at.join("sshd_config"), settings).unwrap();
    let _sshd = Running(
        Command::new("/usr/sbin/sshd")
            .args(["-D", "-f", &path("sshd_config")])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for(ssh_port);

    // The same `ssh`, but with settings that leave the user's own files alone.
    fs::create_dir(at.join("bin")).unwrap();
    let known = path("known_hosts");
    let wrapper = format!(
        "#!/bin/sh\nexec /usr/bin/ssh -F /dev/null -i '{}' -o IdentitiesOnly=yes \
         -o UserKnownHostsFile='{known}' \"$@\"\n",
        path("mine")
    );
    fs::write(at.join("bin/ssh"), wrapper).unwrap();
    fs::set_permissions(at.join("bin/ssh"), fs::Permissions::from_mode(0o700)).unwrap();
    let old = std::env::var("PATH").unwrap();
    // SAFETY: this is the only test in this program, and nothing reads the
    // environment at the same time.
    unsafe { std::env::set_var("PATH", format!("{}:{old}", path("bin"))) };

    let user = std::env::var("USER").unwrap();
    let target = Target {
        host: "localhost".into(),
        port: db_port,
        database: "postgres".into(),
        user: "postgres".into(),
        tls: true,
        ca_file: path("ca.pem"),
        ssh: format!("{user}@127.0.0.1:{ssh_port}"),
        ..Target::default()
    };
    let shop = |target: &Target| connection(DatabaseKind::Postgres, target.clone());
    let dir = TempDir::new().unwrap();
    let engine = engine(&dir, Apis::default());
    let refused = |result: dbguard_core::Result<_>| match result {
        Ok(_) => panic!("this should not connect"),
        Err(e) => e.to_string(),
    };

    // A server that the user has never connected to is not trusted.
    let add = engine.add_connection(shop(&target), login(Some("pw-123"), None));
    let why = refused(add.await);
    assert!(why.contains("Host key verification failed"), "{why}");
    let host_key = fs::read_to_string(at.join("host.pub")).unwrap();
    fs::write(&known, format!("[127.0.0.1]:{ssh_port} {host_key}")).unwrap();

    // The certificate must be from a trusted authority and for this name.
    let unknown = Target {
        ca_file: String::new(),
        ..target.clone()
    };
    let add = engine.add_connection(shop(&unknown), login(Some("pw-123"), None));
    let why = refused(add.await);
    assert!(
        why.contains("certificate") || why.contains("Issuer"),
        "{why}"
    );
    let other_name = Target {
        host: "127.0.0.1".into(),
        ..target.clone()
    };
    let add = engine.add_connection(shop(&other_name), login(Some("pw-123"), None));
    refused(add.await);
    let option = Target {
        ssh: "-oProxyCommand=true".into(),
        ..target.clone()
    };
    let add = engine.add_connection(shop(&option), login(Some("pw-123"), None));
    assert!(refused(add.await).contains("name@example.com"));

    engine
        .add_connection(shop(&target), login(Some("pw-123"), None))
        .await
        .unwrap();
    let mut root = rustls::RootCertStore::empty();
    let ca =
        <rustls::pki_types::CertificateDer as rustls::pki_types::pem::PemObject>::from_pem_file(
            at.join("ca.pem"),
        );
    root.add(ca.unwrap()).unwrap();
    let tls = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(root)
    .with_no_client_auth();
    let (db, connection) = tokio_postgres::connect(
        &format!("host=localhost hostaddr=127.0.0.1 port={db_port} user=postgres password=pw-123 sslmode=require"),
        tokio_postgres_rustls::MakeRustlsConnect::new(tls),
    )
    .await
    .unwrap();
    tokio::spawn(connection);
    db.batch_execute("CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t VALUES (1), (2)")
        .await
        .unwrap();

    let change = propose(&engine, "DELETE FROM t WHERE id = 1").await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let change = engine.approve(&change.id, false).await.unwrap();
    assert_eq!(change.status, Status::Applied, "{}", change.message);
    engine.undo(&change.id).await.unwrap();
    let rows = db.query("SELECT id FROM t", &[]).await.unwrap();
    assert_eq!(rows.len(), 2);

    let open = Command::new("pgrep")
        .args(["-f", &format!("127.0.0.1.*:localhost:{db_port}")])
        .output()
        .unwrap();
    assert!(open.stdout.is_empty(), "a tunnel is still open");
}
