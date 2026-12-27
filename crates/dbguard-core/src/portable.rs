//! Encrypts a file with a passphrase, so that it can be opened on any computer
//! without DBGuard and without this Mac's keychain:
//!
//! ```text
//! openssl enc -d -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 -in backup.enc -out backup
//! ```
//!
//! That format hides the data, but does not prove that nobody edited the file.

use std::{
    io::{Read, Write},
    num::NonZeroU32,
};

use aws_lc_rs::{
    cipher::{AES_256, EncryptionContext, StreamingEncryptingKey, UnboundCipherKey},
    iv::FixedLength,
    pbkdf2, rand,
};

use crate::{Error, Result};

/// As many rounds as OWASP asks for with SHA-256.
const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const PIECE: usize = 1024 * 1024;

fn failed<E>(_: E) -> Error {
    Error::Storage("The encryption library failed.".into())
}

pub fn lock(passphrase: &str, mut from: impl Read, mut to: impl Write) -> Result<()> {
    let mut salt = [0; 8];
    rand::fill(&mut salt).map_err(failed)?;
    let mut derived = [0; 48];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        ROUNDS,
        &salt,
        passphrase.as_bytes(),
        &mut derived,
    );
    let (key, iv) = derived.split_at(32);
    let iv: [u8; 16] = iv.try_into().map_err(failed)?;
    let key = UnboundCipherKey::new(&AES_256, key).map_err(failed)?;
    let context = EncryptionContext::Iv128(FixedLength::from(iv));
    let mut cipher = StreamingEncryptingKey::less_safe_cbc_pkcs7(key, context).map_err(failed)?;

    to.write_all(b"Salted__")?;
    to.write_all(&salt)?;
    let mut plain = vec![0; PIECE];
    let mut sealed = vec![0; PIECE + 16];
    loop {
        let count = from.read(&mut plain)?;
        if count == 0 {
            break;
        }
        let update = cipher
            .update(&plain[..count], &mut sealed)
            .map_err(failed)?;
        to.write_all(update.written())?;
    }
    let (_, update) = cipher.finish(&mut sealed).map_err(failed)?;
    to.write_all(update.written())?;
    Ok(to.flush()?)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn openssl_opens_it() {
        let folder = tempfile::tempdir().unwrap();
        let (locked, open) = (folder.path().join("a.enc"), folder.path().join("a"));
        for size in [0, 15, 16, super::PIECE * 2 + 3] {
            let data: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
            let file = std::fs::File::create(&locked).unwrap();
            super::lock("correct horse battery", data.as_slice(), file).unwrap();
            let run = |passphrase: &str| {
                std::process::Command::new("openssl")
                    .args(["enc", "-d", "-aes-256-cbc", "-pbkdf2", "-iter", "600000"])
                    .args(["-md", "sha256", "-pass", &format!("pass:{passphrase}")])
                    .arg("-in")
                    .arg(&locked)
                    .arg("-out")
                    .arg(&open)
                    .output()
                    .unwrap()
            };
            assert!(run("correct horse battery").status.success());
            assert_eq!(std::fs::read(&open).unwrap(), data);
            let _ = run("wrong horse battery");
            assert!(size == 0 || std::fs::read(&open).unwrap() != data);
        }
    }
}
