//! Reads the connection strings that online services show, such as
//! `postgresql://user:password@host/database`.

use percent_encoding::percent_decode_str;
use serde::Serialize;

use crate::{
    Error, Result,
    model::{DatabaseKind, Service, Target},
    providers,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub kind: DatabaseKind,
    pub target: Target,
    pub password: Option<String>,
    /// The id of the online service, if the host name gives it away.
    pub provider: Option<&'static str>,
}

pub fn is_local(host: &str) -> bool {
    host.starts_with('/') || matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Errors never repeat the text, because it can hold a password.
pub fn parse(text: &str) -> Result<Address> {
    let bad = |why: &str| Error::Blocked(format!("This connection string cannot be used: {why}."));
    let decode = |text: &str| {
        percent_decode_str(text)
            .decode_utf8()
            .map(|t| t.into_owned())
            .map_err(|_| bad("it has a broken % code"))
    };
    let (scheme, rest) = text
        .trim()
        .split_once("://")
        .ok_or_else(|| bad("it should look like postgresql://user:password@host/database"))?;
    let (kind, port, srv) = match scheme.to_lowercase().as_str() {
        "postgres" | "postgresql" => (DatabaseKind::Postgres, 5432, false),
        "mysql" => (DatabaseKind::Mysql, 3306, false),
        "mariadb" => (DatabaseKind::Mariadb, 3306, false),
        "mongodb" => (DatabaseKind::Mongodb, 27017, false),
        "mongodb+srv" => (DatabaseKind::Mongodb, 27017, true),
        "sqlserver" | "mssql" => (DatabaseKind::Sqlserver, 1433, false),
        _ => return Err(bad("this type of database is not supported")),
    };
    let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
    let (place, database) = rest.split_once('/').unwrap_or((rest, ""));
    let (login, hosts) = match place.rsplit_once('@') {
        Some((login, hosts)) => (login, hosts),
        None => ("", place),
    };
    let (user, password) = match login.split_once(':') {
        Some((user, password)) => (user, Some(decode(password)?)),
        None => (login, None),
    };
    let mut target = Target {
        port,
        database: decode(database)?,
        user: decode(user)?,
        srv,
        ..Target::default()
    };
    if hosts.contains(',') {
        target.host = hosts.to_owned(); // a MongoDB replica set
    } else {
        // An IPv6 address is written as [::1]:5432.
        let (host, number) = match hosts.strip_prefix('[').and_then(|h| h.split_once(']')) {
            Some((host, after)) => (host, after.strip_prefix(':')),
            None => match hosts.split_once(':') {
                Some((host, number)) => (host, Some(number)),
                None => (hosts, None),
            },
        };
        target.host = decode(host)?;
        if let Some(number) = number {
            target.port = number
                .parse()
                .map_err(|_| bad("the port is not a number"))?;
        }
    }
    if target.host.is_empty() {
        return Err(bad("the host is missing"));
    }
    for (name, value) in options.split('&').filter_map(|o| o.split_once('=')) {
        if name.eq_ignore_ascii_case("authSource") {
            target.auth_source = decode(value)?;
        }
    }
    target.tls = srv
        || !target
            .host
            .split(',')
            .all(|h| is_local(h.split(':').next().unwrap_or(h)));
    let provider = providers::of(kind, &target.host);
    target.service = match provider.map_or(Service::None, |p| p.service) {
        // Only its MySQL needs a branch. Its PostgreSQL can be copied here.
        Service::Planetscale if kind == DatabaseKind::Postgres => Service::None,
        service => service,
    };
    Ok(Address {
        kind,
        target,
        password: password.filter(|p| !p.is_empty()),
        provider: provider.map(|p| p.id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_strings_that_services_show() {
        let neon = parse("postgresql://neondb_owner:a%40b%2Fc@ep-cool-1.us-east-2.aws.neon.tech/neondb?sslmode=require").unwrap();
        assert_eq!(neon.password.as_deref(), Some("a@b/c"));
        assert_eq!(neon.target.service, Service::Neon);
        assert_eq!((neon.target.port, neon.target.tls), (5432, true));
        assert_eq!(neon.target.database, "neondb");

        let supabase =
            parse("postgresql://postgres.abc:p@w@aws-0-eu.pooler.supabase.com:5432/postgres")
                .unwrap();
        assert_eq!(supabase.target.user, "postgres.abc");
        assert_eq!(supabase.password.as_deref(), Some("p@w"));
        assert_eq!(supabase.target.service, Service::Supabase);

        let atlas = parse(
            "mongodb+srv://me:pw@cluster0.x1.mongodb.net/shop?retryWrites=true&authSource=other",
        )
        .unwrap();
        assert!(atlas.target.srv && atlas.target.tls);
        assert_eq!(atlas.target.auth_source, "other");

        let set = parse("mongodb://a:1,b:2/shop").unwrap();
        assert_eq!(
            (set.target.host.as_str(), set.target.tls),
            ("a:1,b:2", true)
        );
        let local = parse("mysql://root@localhost:3307/shop").unwrap();
        assert_eq!((local.target.port, local.target.tls), (3307, false));
        let six = parse("postgres://u@[::1]:5433/x").unwrap();
        assert_eq!((six.target.host.as_str(), six.target.port), ("::1", 5433));
    }

    #[test]
    fn never_repeats_a_password() {
        for text in [
            "postgres://u:secret-word@host:port/x",
            "oracle://u:secret-word@host/x",
            "u:secret-word@host",
            "postgres://u:secret-word@/x",
        ] {
            let error = parse(text).err().unwrap().to_string();
            assert!(!error.contains("secret-word"), "{error}");
        }
    }
}
