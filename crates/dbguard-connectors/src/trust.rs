//! Certificates of services that sign their own. Without these, the only way to
//! connect would be to trust any server.
//!
//! Sources, both read in December 2026:
//! - <https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem>, and
//!   the same for GovCloud and China. DocumentDB uses them too.
//! - Supabase Root 2021 CA, from the database settings page of any project.

use std::path::{Path, PathBuf};

use base64::Engine;
use dbguard_core::{Error, Result};

const AWS: &str = include_str!("../certificates/aws-rds.pem");
const AWS_GOV: &str = include_str!("../certificates/aws-rds-gov.pem");
const AWS_CHINA: &str = include_str!("../certificates/aws-rds-china.pem");
const SUPABASE: &str = include_str!("../certificates/supabase.pem");

/// The file name and certificates for a host, if DBGuard has any for it.
fn included(host: &str) -> Option<(&'static str, &'static str)> {
    let host = host.to_lowercase();
    let ends = |names: &[&str]| names.iter().any(|n| host.ends_with(n));
    let database = host.contains(".rds.") || host.contains(".docdb.");
    if database && ends(&[".amazonaws.com.cn"]) {
        return Some(("aws-china.pem", AWS_CHINA));
    }
    if ends(&[".rds.amazonaws.com", ".docdb.amazonaws.com"]) {
        // RDS Proxy is the exception: every computer trusts its certificate.
        return match host.split('.').any(|label| label.starts_with("proxy-")) {
            true => None,
            false if host.contains(".us-gov-") => Some(("aws-gov.pem", AWS_GOV)),
            false => Some(("aws.pem", AWS)),
        };
    }
    ends(&[".supabase.com", ".supabase.co"]).then_some(("supabase.pem", SUPABASE))
}

/// Writes the certificates for `host` to a file, because the copy tools can
/// only read files. The file is checked every time, so that an edited one is
/// never used.
pub fn file_for(host: &str, folder: &Path) -> Result<Option<PathBuf>> {
    let Some((name, certificates)) = included(host) else {
        return Ok(None);
    };
    write_if_other(&folder.join(name), certificates).map(Some)
}

fn write_if_other(path: &Path, certificates: &str) -> Result<PathBuf> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(certificates) {
        let folder = path.parent().unwrap_or(path);
        std::fs::create_dir_all(folder)?;
        // Written under another name first, so nobody reads half a file.
        let file = tempfile::NamedTempFile::new_in(folder)?;
        std::fs::write(file.path(), certificates)?;
        file.persist(path).map_err(|e| e.error)?;
    }
    Ok(path.to_owned())
}

/// The certificates that this computer trusts, as a file for the copy tools.
/// They look for such a file themselves, except on Windows, which has none.
pub fn system_file(folder: &Path) -> Result<PathBuf> {
    let ready = ["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt"];
    if !crate::server::needs_port()
        && let Some(path) = ready.iter().map(Path::new).find(|p| p.exists())
    {
        return Ok(path.to_owned());
    }
    let certificates = rustls_native_certs::load_native_certs().certs;
    if certificates.is_empty() {
        return Err(Error::Blocked("No trusted certificates were found.".into()));
    }
    let mut text = String::new();
    for one in certificates {
        text += "-----BEGIN CERTIFICATE-----\n";
        let letters = base64::engine::general_purpose::STANDARD.encode(one);
        for start in (0..letters.len()).step_by(64) {
            text += &letters[start..letters.len().min(start + 64)];
            text.push('\n');
        }
        text += "-----END CERTIFICATE-----\n";
    }
    write_if_other(&folder.join("system.pem"), &text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::{CertificateDer, pem::PemObject};

    #[test]
    fn picks_and_restores_the_right_file() {
        let name = |host| included(host).map(|(name, _)| name);
        assert_eq!(name("a.b.us-east-1.rds.amazonaws.com"), Some("aws.pem"));
        assert_eq!(
            name("a.b.us-gov-west-1.rds.amazonaws.com"),
            Some("aws-gov.pem")
        );
        assert_eq!(
            name("a.b.rds.cn-north-1.amazonaws.com.cn"),
            Some("aws-china.pem")
        );
        assert_eq!(name("p.proxy-abc.us-east-1.rds.amazonaws.com"), None);
        assert_eq!(name("db.abc.supabase.co"), Some("supabase.pem"));
        assert_eq!(name("supabase.co.example.com"), None);

        let folder = tempfile::TempDir::new().unwrap();
        let path = file_for("db.abc.supabase.co", folder.path())
            .unwrap()
            .unwrap();
        std::fs::write(&path, "something else").unwrap();
        file_for("db.abc.supabase.co", folder.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SUPABASE);
    }

    #[test]
    fn every_certificate_can_be_trusted() {
        for (text, least) in [(AWS, 100), (AWS_GOV, 6), (AWS_CHINA, 6), (SUPABASE, 1)] {
            let mut roots = rustls::RootCertStore::empty();
            for certificate in CertificateDer::pem_slice_iter(text.as_bytes()) {
                roots.add(certificate.unwrap()).unwrap();
            }
            assert!(roots.len() >= least);
        }
    }
}
