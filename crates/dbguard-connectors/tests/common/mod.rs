use std::{collections::HashMap, sync::Mutex};

use dbguard_core::{Result, connector::Secrets};

#[allow(dead_code)]
pub mod network;

#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);
impl Secrets for MemorySecrets {
    fn get(&self, id: &str) -> Result<Option<String>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set(&self, id: &str, password: &str) -> Result<()> {
        self.0.lock().unwrap().insert(id.into(), password.into());
        Ok(())
    }
    fn remove(&self, id: &str) -> Result<()> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

/// Everything a test needs around one database.
#[allow(dead_code)]
pub mod shop {
    use std::{sync::Arc, time::Duration};

    use dbguard_connectors::{Connectors, branches::Apis};
    use dbguard_core::{
        connector::Login,
        engine::{Engine, Proposal},
        model::{Change, Connection, DatabaseKind, Target},
        store::Store,
    };
    use tempfile::TempDir;

    use super::MemorySecrets;

    pub fn engine(dir: &TempDir, apis: Apis) -> Engine {
        Engine::new(
            Store::open(&dir.path().join("dbguard.db")).unwrap(),
            Arc::new(Connectors {
                copies: dir.path().join("copies"),
                apis,
            }),
            Arc::new(MemorySecrets::default()),
            Some(Duration::from_secs(300)),
        )
        .unwrap()
    }

    pub fn connection(kind: DatabaseKind, target: Target) -> Connection {
        Connection {
            id: String::new(),
            name: "shop".into(),
            kind,
            target,
            allow_reads: true,
            allow_structure: true,
            environment: None,
            rules: Default::default(),
        }
    }

    pub fn login(password: Option<&str>, token: Option<&str>) -> Login {
        Login {
            password: password.map(str::to_owned),
            token: token.map(str::to_owned),
        }
    }

    pub async fn propose(engine: &Engine, statement: &str) -> Change {
        match engine.propose("shop", statement, "test", "").await.unwrap() {
            Proposal::Change(change) => *change,
            Proposal::Rows(_) => panic!("expected a change"),
        }
    }
}
