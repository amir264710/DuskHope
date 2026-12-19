#![allow(dead_code)]

use std::{
    io::{Read, Write},
    net::{TcpStream, UdpSocket},
    sync::Arc,
    process::{Child, Command},
    time::Duration,
};

use duskhope_protocol::{
    decode_body, encode_frame, voice::VoiceCipher, ClientMsg, Hello, ServerMsg,
};

pub struct Guard(pub Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

pub type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

#[derive(Debug)]
pub struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);
impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(&self, _: &rustls::pki_types::CertificateDer<'_>, _: &[rustls::pki_types::CertificateDer<'_>], _: &rustls::pki_types::ServerName<'_>, _: &[u8], _: rustls::pki_types::UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &rustls::pki_types::CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &rustls::pki_types::CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub fn tls_connect(port: u16) -> Tls {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
        .with_no_client_auth();
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let conn = rustls::ClientConnection::new(Arc::new(cfg), "localhost".try_into().unwrap()).unwrap();
    rustls::StreamOwned::new(conn, tcp)
}

pub fn read_msg(s: &mut Tls) -> ServerMsg {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).unwrap();
    let mut buf = vec![0u8; u32::from_le_bytes(len) as usize];
    s.read_exact(&mut buf).unwrap();
    decode_body(&buf).unwrap()
}

pub struct Cl {
    pub tcp: Tls,
    pub udp: UdpSocket,
    pub id: u32,
    pub cipher: VoiceCipher,
}

pub fn login(port: u16, name: &str) -> Cl {
    let mut tcp = tls_connect(port);
    tcp.write_all(&encode_frame(&Hello::Control { name: name.into(), password: String::new() }).unwrap()).unwrap();
    let ServerMsg::Welcome { user, voice_key, .. } = read_msg(&mut tcp) else { panic!("no welcome") };
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.connect(("127.0.0.1", port)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let cipher = VoiceCipher::new(&voice_key);
    // Register UDP address with a keep-alive and wait for the echo.
    let mut pkt = Vec::new();
    cipher.seal_c2s(user, 1, &[], &mut pkt);
    udp.send(&pkt).unwrap();
    let mut buf = [0u8; 1500];
    let n = udp.recv(&mut buf).unwrap();
    assert!(cipher.open_s2c(&mut buf[..n]).is_some());
    Cl { tcp, udp, id: user, cipher }
}

