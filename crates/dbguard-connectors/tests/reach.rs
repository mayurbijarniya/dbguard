//! Cloud logins and gateways, with small programs that play `aws`, `gcloud`,
//! `az` and Google's proxy. The databases behind them are real local servers.
//! This proves DBGuard's side only: the real clouds still need a real test.

#![cfg(unix)]

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

use common::{
    network::{Running, certificate, folder_of, free_port, run, wait_for},
    shop::{connection, engine, login, propose},
};
use dbguard_connectors::branches::Apis;
use dbguard_core::{
    engine::Engine,
    model::{Auth, Change, DatabaseKind, Status, Target},
};
use tempfile::TempDir;

const RDS: &str = "shop.abc123.us-east-1.rds.amazonaws.com";
/// Passes connections on, and starts a second process as `aws` does.
const FORWARD: &str = r#"
import socket, subprocess, sys, threading
near, far = int(sys.argv[1]), int(sys.argv[2])
subprocess.Popen(["sleep", "987654"])
def copy(a, b):
    try:
        while data := a.recv(65536): b.sendall(data)
    except OSError: pass
    for s in (a, b):
        try: s.shutdown(socket.SHUT_RDWR)
        except OSError: pass
server = socket.create_server(("127.0.0.1", near))
while True:
    a, _ = server.accept()
    b = socket.create_connection(("127.0.0.1", far))
    for pair in ((a, b), (b, a)): threading.Thread(target=copy, args=pair, daemon=True).start()
"#;

fn program(folder: &Path, name: &str, script: &str) {
    let log = folder.join("log").display().to_string();
    let path = folder.join("bin").join(name);
    fs::write(
        &path,
        format!("#!/bin/sh\necho \"{name} $*\" >> '{log}'\n{script}\n"),
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn log(folder: &Path) -> String {
    let text = fs::read_to_string(folder.join("log")).unwrap_or_default();
    let _ = fs::remove_file(folder.join("log"));
    text
}

async fn full_circle(engine: &Engine, target: &Target, kind: DatabaseKind, password: Option<&str>) {
    let added = engine
        .add_connection(connection(kind, target.clone()), login(password, None))
        .await
        .unwrap();
    assert_eq!(
        engine.check_connection(&added.id).await.unwrap().problems,
        []
    );
    let change: Change = propose(engine, "DELETE FROM t WHERE id = 1").await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let change = engine.approve(&change.id, false).await.unwrap();
    assert_eq!(change.status, Status::Applied, "{}", change.message);
    engine.undo(&change.id).await.unwrap();
    engine.remove_connection(&added.id).await.unwrap();
}

async fn refused(engine: &Engine, target: &Target, kind: DatabaseKind) -> String {
    let add = engine.add_connection(
        connection(kind, target.clone()),
        login(Some("token-123"), None),
    );
    match add.await {
        Ok(_) => panic!("this should not connect"),
        Err(e) => e.to_string(),
    }
}

fn postgres_server(at: &Path) -> (Running, u16) {
    let bin = folder_of("initdb");
    fs::write(at.join("password"), "token-123").unwrap();
    let init = "-D data -U postgres --pwfile=password -A scram-sha-256 --no-sync";
    run(bin.join("initdb"), &init.split(' ').collect::<Vec<_>>(), at);
    fs::write(
        at.join("data/pg_hba.conf"),
        "hostssl all certified 127.0.0.1/32 scram-sha-256 clientcert=verify-ca\n\
         hostssl all all 127.0.0.1/32 scram-sha-256\n\
         hostnossl all postgres 127.0.0.1/32 scram-sha-256\n",
    )
    .unwrap();
    for name in ["db.pem", "db.key", "ca.pem"] {
        let to = at.join("data").join(name);
        fs::copy(at.join(name), &to).unwrap();
        fs::set_permissions(to, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let sql = "CREATE ROLE certified SUPERUSER LOGIN PASSWORD 'token-123';
        CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t VALUES (1), (2);\n";
    fs::write(at.join("setup.sql"), sql).unwrap();
    let setup = "exec \"$0\" --single -j -D data postgres < setup.sql";
    // One statement per block, because this mode has its own rules.
    let postgres = bin.join("postgres").display().to_string();
    for line in sql.split(';').map(str::trim).filter(|l| !l.is_empty()) {
        fs::write(at.join("setup.sql"), format!("{line};\n\n")).unwrap();
        run("/bin/sh", &["-c", setup, &postgres], at);
    }
    let port = free_port();
    let options = "-D data -c listen_addresses=127.0.0.1 -c unix_socket_directories= -c ssl=on \
                   -c ssl_cert_file=db.pem -c ssl_key_file=db.key -c ssl_ca_file=ca.pem -p";
    let server = Command::new(postgres)
        .args(options.split_whitespace())
        .arg(port.to_string())
        .current_dir(at)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Running(server);
    wait_for(port);
    (server, port)
}

/// MySQL makes its own authority, whose certificates have no usable name. That
/// is just what Cloud SQL does.
fn mysql_server(at: &Path) -> (Running, u16) {
    let server = &folder_of("mysqld").join("mysqld");
    let data = format!("--datadir={}", at.join("mysql").display());
    run(
        server,
        &["--no-defaults", "--initialize-insecure", &data],
        at,
    );
    fs::write(
        at.join("init.sql"),
        "CREATE USER 'shop'@'%' IDENTIFIED BY 'token-123' REQUIRE X509;\n\
         CREATE USER 'other'@'%' IDENTIFIED BY 'another-password';\n\
         GRANT ALL ON *.* TO 'shop'@'%';\nCREATE DATABASE shop;\n\
         CREATE TABLE shop.t (id int PRIMARY KEY);\nINSERT INTO shop.t VALUES (1), (2);\n",
    )
    .unwrap();
    let port = free_port();
    let server = Command::new(server)
        .args([
            "--no-defaults",
            &data,
            "--bind-address=127.0.0.1",
            "--mysqlx=OFF",
            "--secure-file-priv=NULL",
        ])
        .arg(format!("--port={port}"))
        .arg(format!("--socket={}", at.join("m.sock").display()))
        .arg(format!("--init-file={}", at.join("init.sql").display()))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Running(server);
    wait_for(port);
    (server, port)
}

fn mariadb_server(at: &Path) -> (Running, u16) {
    let bin = folder_of("mariadb-install-db");
    let data = format!("--datadir={}", at.join("mariadb").display());
    let options = [
        "--no-defaults",
        "--auth-root-authentication-method=normal",
        &data,
    ];
    run(bin.join("mariadb-install-db"), &options, at);
    fs::write(
        at.join("mariadb.sql"),
        "CREATE USER 'shop'@'localhost' IDENTIFIED BY 'token-123' REQUIRE SSL;\n\
         GRANT ALL ON *.* TO 'shop'@'localhost';\nCREATE DATABASE shop;\n\
         CREATE TABLE shop.t (id int PRIMARY KEY);\nINSERT INTO shop.t VALUES (1), (2);\n",
    )
    .unwrap();
    let port = free_port();
    let file = |option: &str, name: &str| format!("--{option}={}", at.join(name).display());
    let server = Command::new(folder_of("mariadbd").join("mariadbd"))
        .args(["--no-defaults", &data, "--bind-address=127.0.0.1"])
        .arg(format!("--port={port}"))
        .args([file("socket", "a.sock"), file("init-file", "mariadb.sql")])
        .args([file("ssl-cert", "db.pem"), file("ssl-key", "db.key")])
        .env("TMPDIR", at)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Running(server);
    wait_for(port);
    (server, port)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_logins_and_gateways() {
    let folder = TempDir::with_prefix_in("dbguard-test-", "/tmp").unwrap();
    let at = folder.path();
    fs::create_dir(at.join("bin")).unwrap();
    certificate(at, "db", &format!("DNS:{RDS},DNS:localhost"));
    certificate(at, "me", "DNS:me");
    let ((_postgres, port), (_mysql, mysql_port), (_mariadb, mariadb_port)) =
        std::thread::scope(|s| {
            let mysql = s.spawn(|| mysql_server(at));
            let mariadb = s.spawn(|| mariadb_server(at));
            (
                postgres_server(at),
                mysql.join().unwrap(),
                mariadb.join().unwrap(),
            )
        });
    let path = |name: &str| at.join(name).display().to_string();
    fs::write(at.join("forward.py"), FORWARD).unwrap();
    let forward = at.join("forward.py").display().to_string();
    let port_file = path("port");
    fs::write(at.join("port"), port.to_string()).unwrap();
    program(
        at,
        "aws",
        &format!(
            "case \"$*\" in\n*generate-db-auth-token*) echo token-123;;\n\
             *start-session*)\n  near=$(echo \"$*\" | sed 's/.*localPortNumber\":\\[\"\\([0-9]*\\).*/\\1/')\n  \
             python3 '{forward}' $near $(cat '{port_file}');;\nesac"
        ),
    );
    program(at, "session-manager-plugin", "");
    program(at, "gcloud", "echo token-123");
    program(at, "az", "echo 'Please run az login' >&2; exit 1");
    program(
        at,
        "cloud-sql-proxy",
        &format!("exec python3 '{forward}' $4 {port}"),
    );
    let old = std::env::var("PATH").unwrap();
    // SAFETY: this is the only test in this program, and nothing reads the
    // environment at the same time.
    unsafe { std::env::set_var("PATH", format!("{}:{old}", at.join("bin").display())) };

    let dir = TempDir::new().unwrap();
    let engine = engine(&dir, Apis::default());
    let pg = DatabaseKind::Postgres;
    let direct = Target {
        host: "localhost".into(),
        port,
        database: "postgres".into(),
        user: "postgres".into(),
        tls: true,
        ca_file: path("ca.pem"),
        ..Target::default()
    };

    // AWS: Session Manager for the way in, IAM for the login. The certificate
    // is checked for the database's own name, which no computer can look up.
    let aws = Target {
        host: RDS.into(),
        aws_instance: "i-0123456789abcdef0".into(),
        aws_profile: "work".into(),
        auth: Auth::Aws,
        ..direct.clone()
    };
    full_circle(&engine, &aws, pg, None).await;
    let calls = log(at);
    assert!(calls.contains(&format!(
        "aws --profile work rds generate-db-auth-token --hostname {RDS} --port {port} \
         --region us-east-1 --username postgres"
    )));
    assert!(calls.contains("--region us-east-1 ssm start-session --target i-0123456789abcdef0"));
    // Without the test's own authority, the real one of AWS is used instead.
    let real_authority = Target {
        ca_file: String::new(),
        ..aws.clone()
    };
    let why = refused(&engine, &real_authority, pg).await;
    assert!(
        why.contains("certificate") || why.contains("Issuer"),
        "{why}"
    );
    assert!(dir.path().join("certificates/aws.pem").exists());

    // Google's proxy, with a password and with Google's own login.
    log(at);
    let google = Target {
        host: String::new(),
        google_instance: "my-project:us-central1:shop".into(),
        ..direct.clone()
    };
    full_circle(&engine, &google, pg, Some("token-123")).await;
    let calls = log(at);
    assert!(calls.contains("cloud-sql-proxy --address 127.0.0.1 --port"));
    assert!(calls.contains("my-project:us-central1:shop") && !calls.contains("iam"));
    let iam = Target {
        auth: Auth::Google,
        private_ip: true,
        ..google.clone()
    };
    refused(&engine, &iam, pg).await; // this proxy does not sign in
    assert!(log(at).contains("--private-ip --auto-iam-authn"));

    // A token without a gateway, and what a missing sign-in looks like.
    let token = Target {
        auth: Auth::Google,
        ..direct.clone()
    };
    full_circle(&engine, &token, pg, None).await;
    let azure = Target {
        auth: Auth::Azure,
        ..direct.clone()
    };
    assert!(refused(&engine, &azure, pg).await.contains("az login"));

    // Only the authority is checked, and only when the user says so.
    let no_name = Target {
        host: "127.0.0.1".into(),
        ..direct.clone()
    };
    refused(&engine, &no_name, pg).await;
    let ca_only = Target {
        ca_only: true,
        ..no_name.clone()
    };
    full_circle(&engine, &ca_only, pg, Some("token-123")).await;
    let other_authority = Target {
        ca_file: format!("{}/certificates/aws.pem", dir.path().display()),
        ..ca_only.clone()
    };
    refused(&engine, &other_authority, pg).await;

    // A server that asks for DBGuard's own certificate.
    let certified = Target {
        user: "certified".into(),
        ..direct.clone()
    };
    refused(&engine, &certified, pg).await;
    let certified = Target {
        client_cert: path("me.pem"),
        client_key: path("me.key"),
        ..certified
    };
    full_circle(&engine, &certified, pg, Some("token-123")).await;

    // The same two things on MySQL.
    let mysql = Target {
        host: "127.0.0.1".into(),
        port: mysql_port,
        database: "shop".into(),
        user: "shop".into(),
        tls: true,
        ca_file: path("mysql/ca.pem"),
        client_cert: path("mysql/client-cert.pem"),
        client_key: path("mysql/client-key.pem"),
        ..Target::default()
    };
    refused(&engine, &mysql, DatabaseKind::Mysql).await;
    let mysql = Target {
        ca_only: true,
        ..mysql
    };
    full_circle(&engine, &mysql, DatabaseKind::Mysql, Some("token-123")).await;
    let other_authority = Target {
        ca_file: path("ca.pem"),
        ..mysql.clone()
    };
    let why = refused(&engine, &other_authority, DatabaseKind::Mysql).await;
    assert!(why.contains("encrypted connection failed"), "{why}");
    let wrong_password = Target {
        user: "other".into(),
        ..mysql.clone()
    };
    let why = refused(&engine, &wrong_password, DatabaseKind::Mysql).await;
    assert!(why.contains("Access denied"), "{why}");

    // MariaDB, whose copy tool cannot check a name behind a tunnel by itself.
    let mariadb = Target {
        host: RDS.into(),
        port: mariadb_port,
        aws_instance: "i-0123456789abcdef0".into(),
        ca_file: path("ca.pem"),
        client_cert: String::new(),
        client_key: String::new(),
        ca_only: false,
        ..mysql.clone()
    };
    fs::write(at.join("port"), mariadb_port.to_string()).unwrap();
    full_circle(&engine, &mariadb, DatabaseKind::Mariadb, Some("token-123")).await;

    // Nothing that could be read as an option gets near a program.
    log(at);
    for odd in [
        Target {
            aws_instance: "--profile=x".into(),
            auth: Auth::Password,
            ..aws.clone()
        },
        Target {
            google_instance: "--fuse".into(),
            ..google.clone()
        },
        Target {
            user: "--region=x".into(),
            ..aws.clone()
        },
        Target {
            ssh: "me@example.com".into(),
            ..aws.clone()
        },
        Target {
            tls: false,
            ..token.clone()
        },
    ] {
        refused(&engine, &odd, pg).await;
    }
    assert_eq!(log(at), "");

    // Every gateway is gone, also the second process that it started.
    for name in ["sleep 987654", &forward] {
        let open = Command::new("pgrep").args(["-f", name]).output().unwrap();
        assert!(open.stdout.is_empty(), "{name} still runs");
    }
    let copies = dir.path().join("copies");
    assert_eq!(fs::read_dir(copies).unwrap().count(), 0);
}
