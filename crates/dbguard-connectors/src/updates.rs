//! Looks whether a newer DBGuard exists. It only reads the public address of the
//! newest release, so nothing about the user or this computer is sent. Nothing
//! is downloaded or installed.

use std::time::Duration;

use dbguard_core::{Error, Result};

/// GitHub answers this with the address of the newest release.
pub const NEWEST: &str = "https://github.com/mayurbijarniya/dbguard/releases/latest";

/// The version of the newest release, such as `0.2.0`.
pub async fn newest(address: &str) -> Result<String> {
    let problem = |e: reqwest::Error| {
        Error::Blocked(format!(
            "DBGuard could not look for a new version: {}",
            e.without_url()
        ))
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        // The address is the answer. The page itself is not needed.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("DBGuard")
        .build()
        .map_err(problem)?;
    let answer = client.head(address).send().await.map_err(problem)?;
    answer
        .headers()
        .get("location")
        .and_then(|to| to.to_str().ok())
        .and_then(|to| to.rsplit_once("/releases/tag/v"))
        .map(|(_, version)| version)
        // It is shown in the window, so it must be a version and nothing else.
        .filter(|version| numbers(version).is_some())
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::Blocked("GitHub did not say which version is the newest. Try it later.".into())
        })
}

/// Only finished versions. A trial such as `0.2.0-beta.1` is never offered.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|part| {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| part.parse().ok()).flatten()
    });
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// Whether `found` is newer than `mine`. Somebody with a trial version gets the
/// finished one.
pub fn is_newer(found: &str, mine: &str) -> bool {
    let (base, trial) = match mine.split_once('-') {
        Some((base, _)) => (base, true),
        None => (mine, false),
    };
    match (numbers(found), numbers(base)) {
        (Some(found), Some(mine)) => found > mine || (trial && found == mine),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    #[test]
    fn compares_numbers_and_not_text() {
        for (found, mine, newer) in [
            ("0.1.1", "0.1.0", true),
            ("0.1.10", "0.1.9", true),
            ("1.0.0", "0.9.9", true),
            ("0.1.0", "0.1.0", false),
            ("0.1.0", "0.2.0", false),
            ("0.2.0", "0.2.0-beta.1", true),
            ("0.2.0-beta.1", "0.1.0", false),
            ("nonsense", "0.1.0", false),
            ("0.2", "0.1.0", false),
            ("0.2.0.1", "0.1.0", false),
            ("+1.0.0", "0.1.0", false),
        ] {
            assert_eq!(is_newer(found, mine), newer, "{found} and {mine}");
        }
    }

    /// Answers once, and returns what was asked.
    async fn asked(answer: &str) -> (Result<String>, String) {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/releases/latest", server.local_addr().unwrap());
        let reply = async {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let size = stream.read(&mut request).await.unwrap();
            stream.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&request[..size]).into_owned()
        };
        tokio::join!(newest(&address), reply)
    }

    #[tokio::test]
    async fn reads_the_address_and_says_nothing_about_the_user() {
        let to = |place: &str| {
            format!("HTTP/1.1 302 Found\r\nLocation: {place}\r\nContent-Length: 0\r\n\r\n")
        };
        let (found, request) = asked(&to("https://github.com/a/b/releases/tag/v0.3.12")).await;
        assert_eq!(found.unwrap(), "0.3.12");
        let request = request.to_lowercase();
        assert!(request.contains("user-agent: dbguard\r\n"), "{request}");
        assert!(!request.contains(env!("CARGO_PKG_VERSION")), "{request}");

        for wrong in [
            to("https://github.com/a/b/releases"),
            to("https://github.com/a/b/releases/tag/v1.0.0<b>"),
            to("https://github.com/login"),
            "HTTP/1.1 500 Broken\r\nContent-Length: 0\r\n\r\n".to_owned(),
        ] {
            assert!(asked(&wrong).await.0.is_err(), "{wrong}");
        }
        assert!(newest("http://127.0.0.1:1/").await.is_err());
    }
}
