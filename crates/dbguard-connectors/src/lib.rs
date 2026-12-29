//! One module per database, plus the ways to reach and copy online ones.

mod alive;
mod backup;
pub mod branches;
mod bridge;
mod encryption;
pub mod migrate;
pub mod mongodb;
pub mod mysql;
pub mod postgres;
mod reach;
pub mod sample;
mod server;
mod space;
pub mod sqlite;
pub mod sqlserver;
mod tools;
mod trust;
pub mod updates;

use std::path::PathBuf;

use branches::{Apis, Neon, PlanetScale};
use dbguard_core::{
    Error, Result,
    connector::{Connector, ConnectorFactory, Login},
    model::{Connection, DatabaseKind, Service, Target},
    providers,
};

/// Opens the right connector for each database.
#[derive(Clone)]
pub struct Connectors {
    /// Folder for temporary copies. Everything in it may be deleted at start.
    pub copies: PathBuf,
    pub apis: Apis,
}

impl Connectors {
    /// How large a database may be to be copied, in GB.
    pub fn set_largest_copy(gb: u32) {
        space::set_largest_copy(gb);
    }

    /// Stops programs that a crash left running. Call this once, before anything
    /// else uses the folder.
    pub fn clean_start(&self) {
        reach::stop_leftovers(&self.copies);
    }

    fn build(&self, c: &Connection, target: Target, login: Login) -> Result<Box<dyn Connector>> {
        let Login { password, token } = login;
        Ok(match c.kind {
            DatabaseKind::Sqlite => Box::new(sqlite::Sqlite::new(&target.path, &self.copies)),
            DatabaseKind::Postgres => {
                let neon = match target.service {
                    Service::Neon => Some(Neon::new(
                        &self.apis,
                        &target.project,
                        &target.host,
                        token,
                        &c.id,
                    )?),
                    _ => None,
                };
                let db = postgres::Postgres::new(target, password, &self.copies);
                Box::new(match neon {
                    Some(neon) => db.on_neon(neon),
                    None => db,
                })
            }
            DatabaseKind::Mysql | DatabaseKind::Mariadb => {
                let flavor = mysql::Flavor::of(c.kind);
                let planetscale = match target.service {
                    Service::Planetscale => Some(PlanetScale::new(
                        &self.apis,
                        &target.project,
                        &target.database,
                        token,
                        &c.id,
                    )?),
                    _ => None,
                };
                let db = mysql::Mysql::new(flavor, target, password, &self.copies);
                Box::new(match planetscale {
                    Some(service) => db.on_planetscale(service),
                    None => db,
                })
            }
            DatabaseKind::Mongodb => Box::new(mongodb::Mongo::new(target, password, &self.copies)),
            DatabaseKind::Sqlserver => Box::new(sqlserver::SqlServer::new(target, password, &c.id)),
        })
    }
}

impl ConnectorFactory for Connectors {
    fn open(&self, c: &Connection, login: Login) -> Result<Box<dyn Connector>> {
        // Some drivers ask for the program's default encryption library. This
        // fails only when it was already set.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        providers::check(c.kind, &c.target)?;
        let mut target = c.target.clone();
        if target.tls && target.ca_file.is_empty() {
            let folder = self.copies.with_file_name("certificates");
            if let Some(file) = trust::file_for(&target.host, &folder)? {
                target.ca_file = file.to_string_lossy().into_owned();
            }
        }
        if target.ca_only && target.ca_file.is_empty() {
            return Err(Error::Blocked(
                "Choose the server's certificate file, because its name cannot be checked.".into(),
            ));
        }
        if !reach::needed(&target) {
            return self.build(c, target, login);
        }
        let (factory, connection) = (self.clone(), c.clone());
        let make = move |target, login| factory.build(&connection, target, login);
        Ok(Box::new(reach::Reach::new(
            c.kind,
            target,
            login,
            &self.copies,
            Box::new(make),
        )?))
    }
}
