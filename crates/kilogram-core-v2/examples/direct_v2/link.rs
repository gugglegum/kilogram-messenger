//! Test-only TLS adapter. Each launch generates a fresh certificate. The
//! trusted controller pairs these out of band and never handles data frames.
use anyhow::{Context, Result, ensure};
use kilogram_core_v2::{Envelope, Frontier, Id, RangeReceipt, Receipt};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(8);
const LIMIT: usize = 128 * 1024;

#[derive(Serialize, Deserialize)]
pub enum Frame {
    Original(Envelope),
    Stored(Receipt),
    StoredBatch(Vec<Receipt>),
    Range(RangeReceipt),
    Resume(Frontier),
}

trait Pipe: Read + Write {}
impl<T: Read + Write> Pipe for T {}

pub struct Link {
    keys: rcgen::CertifiedKey<rcgen::KeyPair>,
    listener: Option<TcpListener>,
    stream: Option<Box<dyn Pipe>>,
}

fn configure(socket: &TcpStream) -> Result<()> {
    ensure!(socket.peer_addr()?.ip().is_loopback(), "loopback only");
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.set_nodelay(true)?;
    Ok(())
}

impl Link {
    pub fn new() -> Result<Self> {
        Ok(Self {
            keys: rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])?,
            listener: None,
            stream: None,
        })
    }

    pub fn certificate(&self) -> &[u8] {
        self.keys.cert.der().as_ref()
    }

    pub fn listen(&mut self) -> Result<u16> {
        self.stream = None;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        self.listener = Some(listener);
        Ok(port)
    }

    pub fn connect(&mut self, port: Option<u16>, certificate: Vec<u8>) -> Result<()> {
        self.stream = None;
        let expected = CertificateDer::from(certificate);
        let mut roots = RootCertStore::empty();
        roots.add(expected.clone())?;
        let certs = vec![self.keys.cert.der().clone()];
        let key = PrivatePkcs8KeyDer::from(self.keys.signing_key.serialize_der()).into();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let versions = &[&rustls::version::TLS13];
        let pipe: Box<dyn Pipe> = if let Some(port) = port {
            let config = ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)?
                .with_root_certificates(roots)
                .with_client_auth_cert(certs, key)?;
            let mut socket = TcpStream::connect_timeout(
                &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                TIMEOUT,
            )?;
            configure(&socket)?;
            let mut session = ClientConnection::new(Arc::new(config), "localhost".try_into()?)?;
            session.complete_io(&mut socket)?;
            ensure!(
                session.peer_certificates().and_then(|chain| chain.first()) == Some(&expected),
                "server pin"
            );
            Box::new(StreamOwned::new(session, socket))
        } else {
            let verifier =
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                    .build()?;
            let config = ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)?
                .with_client_cert_verifier(verifier)
                .with_single_cert(certs, key)?;
            let (mut socket, _) = self.listener.take().context("no listener")?.accept()?;
            configure(&socket)?;
            let mut session = ServerConnection::new(Arc::new(config))?;
            session.complete_io(&mut socket)?;
            ensure!(
                session.peer_certificates().and_then(|chain| chain.first()) == Some(&expected),
                "client pin"
            );
            Box::new(StreamOwned::new(session, socket))
        };
        self.stream = Some(pipe);
        Ok(())
    }

    pub fn send(&mut self, scope: Id, frame: Frame) -> Result<Id> {
        let data = postcard::to_allocvec(&(scope, frame))?;
        ensure!(data.len() <= LIMIT, "oversize frame");
        let socket = self.stream.as_mut().context("not connected")?;
        socket.write_all(&(data.len() as u32).to_be_bytes())?;
        socket.write_all(&data)?;
        socket.flush()?;
        Ok(*blake3::hash(&data).as_bytes())
    }

    pub fn take(&mut self, scope: Id) -> Result<(Id, Frame)> {
        let socket = self.stream.as_mut().context("not connected")?;
        let mut size = [0; 4];
        socket.read_exact(&mut size)?;
        let len = u32::from_be_bytes(size) as usize;
        ensure!((1..=LIMIT).contains(&len), "frame size");
        let mut data = vec![0; len];
        socket.read_exact(&mut data)?;
        let ((actual, frame), extra) = postcard::take_from_bytes::<(Id, Frame)>(&data)?;
        ensure!(actual == scope && extra.is_empty(), "frame scope");
        Ok((*blake3::hash(&data).as_bytes(), frame))
    }
}
