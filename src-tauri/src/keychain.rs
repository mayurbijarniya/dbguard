//! Passwords and keys, in the system's own keychain.

use dbguard_core::{Error, Result, connector::Secrets};

pub struct Keychain;

fn problem(e: keyring::Error) -> Error {
    Error::Storage(format!("The system keychain said: {e}"))
}

impl Secrets for Keychain {
    fn get(&self, id: &str) -> Result<Option<String>> {
        match keyring::Entry::new("dbguard", id).and_then(|e| e.get_password()) {
            Ok(password) => Ok(Some(password)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(problem(e)),
        }
    }
    fn set(&self, id: &str, password: &str) -> Result<()> {
        keyring::Entry::new("dbguard", id)
            .and_then(|e| e.set_password(password))
            .map_err(problem)
    }
    fn remove(&self, id: &str) -> Result<()> {
        match keyring::Entry::new("dbguard", id).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(problem(e)),
        }
    }
}
