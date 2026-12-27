//! Encryption for drivers and copy tools that cannot check a certificate
//! through a tunnel, or one without a usable name. They talk to a socket in a
//! private folder, and this passes everything on over a connection whose
//! certificate was checked. Windows has no such sockets, so there it is a port
//! that only this computer reaches, and the database still asks for the login.

use std::{
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use aws_lc_rs::{
    encoding::{AsDer, PublicKeyX509Der},
    rsa::{KeySize, OAEP_SHA1_MGF1SHA1, OaepPrivateDecryptingKey, PrivateDecryptingKey},
};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use dbguard_core::{Error, Result, model::Target};
use rustls::pki_types::ServerName;
use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_rustls::TlsConnector;

use crate::{
    encryption::tls_config,
    server::{needs_port, socket_folder},
    sqlite::COPY_PREFIX,
};

#[cfg(unix)]
const SOCKET: &str = "bridge.sock";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Encryption begins with the first byte, as in MongoDB.
    AtOnce,
    /// MySQL and MariaDB say hello first and then turn encryption on.
    AfterHello,
}

/// Where the near side connects to.
#[derive(Debug, Clone)]
pub enum Address {
    #[cfg_attr(windows, allow(dead_code))]
    Socket(PathBuf),
    /// On 127.0.0.1.
    Port(u16),
}

pub struct Bridge {
    work: JoinHandle<()>,
    address: Address,
    _socket: TempDir,
    problem: Arc<Mutex<Option<String>>>,
    /// Tells a later start about the socket's folder after a crash.
    _note: TempDir,
}

/// Whether the drivers cannot make this encrypted connection themselves.
pub fn needed(target: &Target) -> bool {
    target.tls && (!target.tunnel_to.is_empty() || target.ca_only || !target.client_cert.is_empty())
}

#[derive(Clone)]
struct Far {
    tls: TlsConnector,
    name: ServerName<'static>,
    host: String,
    port: u16,
    start: Start,
}

/// One MySQL packet: three bytes of length, one of order, then the content.
struct Packet {
    order: u8,
    content: Vec<u8>,
}

impl Packet {
    async fn read(from: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        let mut head = [0; 4];
        from.read_exact(&mut head).await?;
        let length = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
        if length == 0 || length > 1024 * 1024 {
            return Err(io::Error::other("the server's hello was not understood"));
        }
        let mut content = vec![0; length];
        from.read_exact(&mut content).await?;
        Ok(Self {
            order: head[3],
            content,
        })
    }

    async fn write(&self, to: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        let mut all = (self.content.len() as u32).to_le_bytes()[..3].to_vec();
        all.push(self.order);
        all.extend(&self.content);
        to.write_all(&all).await?;
        to.flush().await
    }
}

/// On a port, MySQL's drivers do not send a password as it is. They ask for a
/// key and lock it. The far side expects none of that on an encrypted
/// connection, so the bridge answers with a key of its own.
struct PasswordKey {
    private: OaepPrivateDecryptingKey,
    public: Vec<u8>,
}

impl PasswordKey {
    fn new() -> io::Result<Self> {
        let failed = |_| io::Error::other("a key could not be made");
        let private = PrivateDecryptingKey::generate(KeySize::Rsa2048).map_err(failed)?;
        let der: PublicKeyX509Der = private.public_key().as_der().map_err(failed)?;
        let text = BASE64_STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = (0..text.len())
            .step_by(64)
            .map(|at| &text[at..text.len().min(at + 64)])
            .collect();
        let public = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            lines.join("\n")
        );
        Ok(Self {
            private: OaepPrivateDecryptingKey::new(private).map_err(failed)?,
            public: public.into_bytes(),
        })
    }

    /// `salt` is what the server sent for this login.
    fn open(&self, locked: &[u8], salt: &[u8]) -> io::Result<Vec<u8>> {
        let mut room = vec![0; self.private.min_output_size()];
        let found = self
            .private
            .decrypt(&OAEP_SHA1_MGF1SHA1, locked, &mut room, None)
            .map_err(|_| io::Error::other("the login was not understood"))?;
        Ok(found
            .iter()
            .zip(salt.iter().cycle())
            .map(|(a, b)| a ^ b)
            .collect())
    }
}

/// The 20 random bytes in a hello, which come in two parts.
fn salt_in_hello(hello: &[u8]) -> Option<Vec<u8>> {
    let end = hello.iter().skip(1).position(|b| *b == 0)? + 1;
    let first = hello.get(end + 5..end + 13)?;
    let second = hello.get(end + 32..end + 44)?;
    Some([first, second].concat())
}

/// The bit that offers or asks for encryption.
const SSL: u8 = 0x08;

impl Far {
    async fn reach(&self) -> io::Result<TcpStream> {
        let stream = TcpStream::connect((self.host.as_str(), self.port)).await?;
        crate::alive::watch(&stream)?;
        Ok(stream)
    }

    async fn pass_on(&self, mut near: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
        let stream = self.reach().await?;
        let mut far = match self.start {
            Start::AtOnce => self.tls.connect(self.name.clone(), stream).await?,
            Start::AfterHello => match self.after_hello(&mut near, stream).await? {
                Some(far) => far,
                None => return Ok(()),
            },
        };
        // Either side may simply hang up from here on.
        let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
        Ok(())
    }

    /// Turns encryption on between the hello and the login. The near side is
    /// told that there is none, so the order numbers differ by one until the
    /// login is over.
    async fn after_hello(
        &self,
        near: &mut (impl AsyncRead + AsyncWrite + Unpin),
        mut stream: TcpStream,
    ) -> io::Result<Option<tokio_rustls::client::TlsStream<TcpStream>>> {
        let mut hello = Packet::read(&mut stream).await?;
        if hello.content[0] == 0xff {
            hello.write(near).await?; // such as "too many connections"
            return Ok(None);
        }
        // After the version text come 4 + 8 + 1 bytes, then the abilities.
        let abilities = hello.content.iter().skip(1).position(|b| *b == 0);
        let byte = abilities
            .and_then(|end| hello.content.get_mut(1 + end + 1 + 13 + 1))
            .ok_or_else(|| io::Error::other("the server's hello was not understood"))?;
        if *byte & SSL == 0 {
            return Err(io::Error::other("the server does not offer encryption"));
        }
        *byte &= !SSL;
        let mut salt = salt_in_hello(&hello.content).unwrap_or_default();
        hello.write(near).await?;

        let mut login = Packet::read(near).await?;
        if login.content.len() < 32 {
            return Err(io::Error::other("the login was not understood"));
        }
        login.content[1] |= SSL;
        // The first 32 bytes alone mean "encrypt now". They hold no secret.
        let ask = Packet {
            order: login.order,
            content: login.content[..32].to_vec(),
        };
        ask.write(&mut stream).await?;
        let mut far = self.tls.connect(self.name.clone(), stream).await?;
        // How far the order numbers of the far side are ahead.
        let mut ahead: u8 = 1;
        login.order = login.order.wrapping_add(ahead);
        login.write(&mut far).await?;
        loop {
            let mut answer = Packet::read(&mut far).await?;
            answer.order = answer.order.wrapping_sub(ahead);
            answer.write(near).await?;
            match answer.content[..] {
                [0x00 | 0xff, ..] => return Ok(Some(far)), // accepted or refused
                [0x01, 0x03] => {} // "I remember this password": more follows
                _ => {
                    if let [0xfe, rest @ ..] = &answer.content[..] {
                        // Another way to log in, with its own random bytes.
                        let name = rest.iter().position(|b| *b == 0);
                        let new = name.and_then(|end| rest.get(end + 1..end + 21));
                        salt = new.unwrap_or_default().to_vec();
                    }
                    let mut reply = Packet::read(near).await?;
                    if answer.content == [0x01, 0x04] && reply.content == [0x02] {
                        let key = PasswordKey::new()?;
                        let mut content = vec![0x01];
                        content.extend(&key.public);
                        let order = reply.order.wrapping_add(1);
                        Packet { order, content }.write(near).await?;
                        reply = Packet::read(near).await?;
                        reply.content = key.open(&reply.content, &salt)?;
                        // Two packets that the far side does not know about.
                        ahead = ahead.wrapping_sub(2);
                    }
                    reply.order = reply.order.wrapping_add(ahead);
                    reply.write(&mut far).await?;
                }
            }
        }
    }
}

enum Listener {
    #[cfg(unix)]
    Socket(tokio::net::UnixListener),
    Port(TcpListener),
}

/// Passes on what one program sends, and keeps the reason of a failure.
fn serve(
    far: &Far,
    near: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    problem: &Arc<Mutex<Option<String>>>,
) {
    let (far, problem) = (far.clone(), problem.clone());
    tokio::spawn(async move {
        if let Err(e) = far.pass_on(near).await
            && let Ok(mut problem) = problem.lock()
        {
            *problem = Some(e.to_string());
        }
    });
}

impl Bridge {
    pub fn address(&self) -> Address {
        self.address.clone()
    }

    /// Why the encrypted side failed, which the near side cannot see.
    pub fn explain(&self, error: Error) -> Error {
        match self.problem.lock().ok().and_then(|p| p.clone()) {
            Some(why) => Error::Database(format!("The encrypted connection failed: {why}")),
            None => error,
        }
    }

    pub async fn open(target: &Target, copies: &Path, start: Start) -> Result<Self> {
        let name = ServerName::try_from(target.real_host().to_owned())
            .map_err(|_| Error::Blocked("The host is not valid.".into()))?;
        let far = Far {
            tls: TlsConnector::from(Arc::new(tls_config(target)?)),
            name: name.clone(),
            host: target.host.clone(),
            port: target.port,
            start,
        };
        if start == Start::AtOnce {
            // Tried once now, because MongoDB's driver would keep on trying.
            let failed = |e| Error::Database(format!("The encrypted connection failed: {e}"));
            let stream = far.reach().await.map_err(failed)?;
            drop(far.tls.connect(name, stream).await.map_err(failed)?);
        }

        std::fs::create_dir_all(copies)?;
        let note = TempDir::with_prefix_in(COPY_PREFIX, copies)?;
        let socket = socket_folder(&note)?;
        let (listener, address) = if needs_port() {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let port = listener.local_addr()?.port();
            (Listener::Port(listener), Address::Port(port))
        } else {
            #[cfg(unix)]
            {
                let path = socket.path().join(SOCKET);
                let listener = tokio::net::UnixListener::bind(&path)?;
                (Listener::Socket(listener), Address::Socket(path))
            }
            #[cfg(not(unix))]
            unreachable!("Windows always needs a port")
        };
        let problem = Arc::new(Mutex::new(None));
        let last = problem.clone();
        let work = tokio::spawn(async move {
            loop {
                match &listener {
                    #[cfg(unix)]
                    Listener::Socket(from) => match from.accept().await {
                        Ok((near, _)) => serve(&far, near, &last),
                        Err(_) => break,
                    },
                    Listener::Port(from) => match from.accept().await {
                        Ok((near, _)) => serve(&far, near, &last),
                        Err(_) => break,
                    },
                }
            }
        });
        Ok(Self {
            work,
            address,
            _socket: socket,
            problem,
            _note: note,
        })
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.work.abort();
    }
}
