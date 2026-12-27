//! Encrypts what DBGuard saves about databases and changes.
//!
//! An agent runs as the same user, so it can open DBGuard's files. Sealing
//! them hides the rows inside, and shows when something else edited them. The
//! key is in the system keychain.

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand,
};
use std::io::{Read, Write};

use serde::{Serialize, de::DeserializeOwned};

use crate::{Error, Result, connector::Secrets};

const KEY_NAME: &str = "vault-key";
const KEY_LEN: usize = 32;
/// Large files are sealed in pieces, so that they never have to fit in memory.
const PIECE: usize = 4 * 1024 * 1024;

pub struct Vault(LessSafeKey);

fn failed<E>(_: E) -> Error {
    Error::Storage("The encryption library failed.".into())
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect();
    let digits = digits.filter(|d| d.len() % 2 == 0)?;
    Some(digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect())
}

impl Vault {
    /// Takes the key from the keychain, or makes one the first time.
    pub fn open(secrets: &dyn Secrets) -> Result<Self> {
        let key = match secrets.get(KEY_NAME)? {
            Some(text) => from_hex(&text)
                .filter(|k| k.len() == KEY_LEN)
                .ok_or_else(|| Error::Storage("The key in the keychain is damaged.".into()))?,
            None => {
                let mut key = vec![0; KEY_LEN];
                rand::fill(&mut key).map_err(failed)?;
                secrets.set(KEY_NAME, &to_hex(&key))?;
                key
            }
        };
        let key = UnboundKey::new(&AES_256_GCM, &key).map_err(failed)?;
        Ok(Self(LessSafeKey::new(key)))
    }

    /// `label` says what this is. The same label is needed to open it, so one
    /// sealed value cannot be put in the place of another.
    pub fn seal<T: Serialize>(&self, label: &str, value: &T) -> Result<Vec<u8>> {
        let mut data = serde_json::to_vec(value).map_err(|e| Error::Storage(e.to_string()))?;
        let mut nonce = [0; NONCE_LEN];
        rand::fill(&mut nonce).map_err(failed)?;
        self.0
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(label),
                &mut data,
            )
            .map_err(failed)?;
        Ok([nonce.as_slice(), &data].concat())
    }

    /// `None` when another program changed it, or another key made it.
    pub fn open_sealed<T: DeserializeOwned>(&self, label: &str, sealed: &[u8]) -> Option<T> {
        let (nonce, data) = sealed.split_at_checked(NONCE_LEN)?;
        let mut data = data.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let plain = self
            .0
            .open_in_place(nonce, Aad::from(label), &mut data)
            .ok()?;
        serde_json::from_slice(plain).ok()
    }

    /// Each piece knows its number and whether it is the last one, so pieces
    /// cannot be left out, repeated or put in another order.
    pub fn seal_file(&self, label: &str, mut from: impl Read, mut to: impl Write) -> Result<()> {
        let mut number = 0_u64;
        let mut piece = read_piece(&mut from)?;
        loop {
            let next = read_piece(&mut from)?;
            let last = next.is_empty();
            let mut nonce = [0; NONCE_LEN];
            rand::fill(&mut nonce).map_err(failed)?;
            self.0
                .seal_in_place_append_tag(
                    Nonce::assume_unique_for_key(nonce),
                    Aad::from(format!("{label} {number} {last}")),
                    &mut piece,
                )
                .map_err(failed)?;
            to.write_all(&nonce)?;
            to.write_all(&piece)?;
            if last {
                return Ok(to.flush()?);
            }
            piece = next;
            number += 1;
        }
    }

    pub fn open_file(&self, label: &str, from: impl Read, mut to: impl Write) -> Result<()> {
        let damaged = || Error::Storage("The backup file was edited or damaged.".into());
        let size = NONCE_LEN + PIECE + AES_256_GCM.tag_len();
        let mut from = from;
        let mut read = || -> Result<Vec<u8>> {
            let mut piece = Vec::new();
            from.by_ref().take(size as u64).read_to_end(&mut piece)?;
            Ok(piece)
        };
        let mut number = 0_u64;
        let mut piece = read()?;
        loop {
            let next = read()?;
            let last = next.is_empty();
            let (nonce, data) = piece.split_at_mut_checked(NONCE_LEN).ok_or_else(damaged)?;
            let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| damaged())?;
            let label = Aad::from(format!("{label} {number} {last}"));
            let plain = self
                .0
                .open_in_place(nonce, label, data)
                .map_err(|_| damaged())?;
            to.write_all(plain)?;
            if last {
                return Ok(to.flush()?);
            }
            piece = next;
            number += 1;
        }
    }
}

fn read_piece(from: &mut impl Read) -> Result<Vec<u8>> {
    let mut piece = Vec::new();
    from.take(PIECE as u64).read_to_end(&mut piece)?;
    Ok(piece)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct OneSecret(Mutex<Option<String>>);
    impl Secrets for OneSecret {
        fn get(&self, _: &str) -> Result<Option<String>> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn set(&self, _: &str, secret: &str) -> Result<()> {
            *self.0.lock().unwrap() = Some(secret.into());
            Ok(())
        }
        fn remove(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn seals_files_in_pieces() {
        let vault = Vault::open(&OneSecret::default()).unwrap();
        let whole = NONCE_LEN + PIECE + 16;
        for size in [0, 10, PIECE, PIECE * 2 + 5] {
            let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let (mut sealed, mut opened) = (Vec::new(), Vec::new());
            vault.seal_file("a", data.as_slice(), &mut sealed).unwrap();
            vault
                .open_file("a", sealed.as_slice(), &mut opened)
                .unwrap();
            assert_eq!(opened, data);
            let refused = |bytes: &[u8]| vault.open_file("a", bytes, std::io::sink()).is_err();
            assert!(
                vault
                    .open_file("b", sealed.as_slice(), std::io::sink())
                    .is_err()
            );
            let mut edited = sealed.clone();
            *edited.last_mut().unwrap() ^= 1;
            assert!(refused(&edited) && refused(&[]));
            if sealed.len() > whole {
                assert!(refused(&sealed[..whole]), "a missing end");
                assert!(refused(&sealed[whole..]), "a missing start");
            }
        }
    }

    #[test]
    fn notices_every_edit() {
        let secrets = OneSecret::default();
        let sealed = Vault::open(&secrets).unwrap().seal("a", &"secret").unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"secret"));

        let again = Vault::open(&secrets).unwrap();
        let opened: Option<String> = again.open_sealed("a", &sealed);
        assert_eq!(opened.as_deref(), Some("secret"));
        assert_eq!(again.open_sealed::<String>("b", &sealed), None);
        for i in 0..sealed.len() {
            let mut edited = sealed.clone();
            edited[i] ^= 1;
            assert_eq!(again.open_sealed::<String>("a", &edited), None, "byte {i}");
        }
        assert_eq!(again.open_sealed::<String>("a", &sealed[..5]), None);
        let other = Vault::open(&OneSecret::default()).unwrap();
        assert_eq!(other.open_sealed::<String>("a", &sealed), None);
    }
}
