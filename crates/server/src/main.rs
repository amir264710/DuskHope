//! DuskHope server: SFU-style voice relay (UDP) + control/chat (TCP) + file transfer (TCP).
//!
//! Voice never gets decoded or mixed on the server: each Opus frame is authenticated,
//! then re-encrypted and forwarded to the other members of the sender's channel.

mod files;
mod state;
mod tls;
mod voice;
mod web;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use clap::Parser;
use duskhope_protocol::{
    decode_body, decode_body_with, encode_frame, encode_frame_with, ClientMsg, Codec, Hello, ServerMsg,
    MAX_CHAT_LEN, MAX_FRAME,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};

use state::{Session, State};

pub type Conn = tokio_rustls::server::TlsStream<TcpStream>;

#[derive(Parser)]
#[command(version, about = "DuskHope voice server")]
struct Args {
    /// Address for both TCP (control, files) and UDP (voice).
    #[arg(long, default_value = "0.0.0.0:7878")]
    bind: SocketAddr,
    /// Where shared files are stored.
    #[arg(long, default_value = "files")]
    files_dir: PathBuf,
    /// Max size of one shared file in MiB.
    #[arg(long, default_value_t = 512)]
    max_file_mib: u64,
    /// PEM certificate chain (e.g. Let's Encrypt). Omit to use a self-signed certificate.
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<PathBuf>,
    /// PEM private key matching --tls-cert.
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<PathBuf>,
    /// Where the self-signed certificate is stored/generated.
    #[arg(long, default_value = "tls")]
    tls_dir: PathBuf,
    /// Extra DNS names / IPs for the self-signed certificate.
    #[arg(long)]
    tls_name: Vec<String>,
    /// Require this password to log in (also read from DUSKHOPE_PASSWORD).
    #[arg(long, env = "DUSKHOPE_PASSWORD", hide_env_values = true)]
    password: Option<String>,
    /// UDP address for WebTransport (QUIC) so browsers can connect. Needs a certificate a
    /// browser trusts (Let's Encrypt via --tls-cert/--tls-key). Use "off" to disable.
    #[arg(long, default_value = "0.0.0.0:7879")]
    web_bind: String,
    /// Only accept browser sessions from this page origin (repeatable), e.g. https://chat.example.com.
    /// Default: any origin (the server password still applies).
    #[arg(long)]
    web_origin: Vec<String>,
    /// UDP receive sockets (SO_REUSEPORT); 0 = one per CPU core.
    #[arg(long, default_value_t = 0)]
    voice_workers: usize,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
    ).init();
    let args = Args::parse();

    tokio::fs::create_dir_all(&args.files_dir).await?;
    let (cert_path, key_path) = tls::resolve_paths(args.tls_cert.as_deref(), args.tls_key.as_deref(), &args.tls_dir, &args.tls_name)?;
    let acceptor = tls::acceptor(&cert_path, &key_path)?;
    let state = Arc::new(State::new(args.files_dir.clone(), args.max_file_mib << 20, args.password.clone()));

    voice::spawn(state.clone(), args.bind, if args.voice_workers == 0 {
            std::thread::available_parallelism().map_or(1, |n| n.get())
        } else {
            args.voice_workers
        }).await?;

    if args.web_bind != "off" {
        let addr: SocketAddr = args.web_bind.parse().map_err(|e| anyhow::anyhow!("--web-bind: {e}"))?;
        web::spawn(state.clone(), addr, &cert_path, &key_path, args.web_origin.clone()).await?;
    }

    let listener = TcpListener::bind(args.bind).await?;
    info!("listening on {} (tcp+udp)", args.bind);
    loop {
        let (sock, peer) = listener.accept().await?;
        sock.set_nodelay(true).ok();
        let state = state.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_conn(state, acceptor, sock, peer).await {
                if e.to_string().contains("close_notify") {
                    tracing::debug!("{peer}: {e}");
                } else {
                    warn!("{peer}: {e}");
                }
            }
        });
    }
}

/// Constant-time comparison so password checks don't leak length-of-match timing.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut d = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        d |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    d == 0
}

pub async fn read_frame<R: AsyncRead + Unpin>(sock: &mut R, buf: &mut Vec<u8>) -> anyhow::Result<()> {
    let mut len = [0u8; 4];
    sock.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    anyhow::ensure!(len <= MAX_FRAME, "frame too large");
    buf.resize(len, 0);
    sock.read_exact(buf).await?;
    Ok(())
}

/// First frame decides what this connection is: a control session or a file transfer.
async fn handle_conn(state: Arc<State>, acceptor: TlsAcceptor, tcp: TcpStream, peer: SocketAddr) -> anyhow::Result<()> {
    let mut sock = tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(tcp)).await??;
    let mut buf = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), read_frame(&mut sock, &mut buf)).await??;

    match decode_body::<Hello>(&buf)? {
        Hello::Control { name, password } => {
            if !password_ok(&state, &password) {
                let _ = sock.write_all(&encode_frame(&ServerMsg::Error("wrong password".into()))?).await;
                let _ = sock.shutdown().await;
                anyhow::bail!("wrong password");
            }
            let (rd, wr) = tokio::io::split(sock);
            control_session(state, rd, wr, peer, name, Codec::Postcard, None).await
        }
        Hello::File(req) => files::handle(state, sock, req).await,
    }
}

pub fn password_ok(state: &State, given: &str) -> bool {
    match &state.password {
        Some(want) => ct_eq(want.as_bytes(), given.as_bytes()),
        None => true,
    }
}

/// One logged-in control connection. Generic over the byte stream (TLS-over-TCP for native
/// clients, a WebTransport bidi stream for browsers) and the body codec.
pub async fn control_session<R, W>(
    state: Arc<State>,
    mut rd: R,
    mut wr: W,
    peer: SocketAddr,
    name: String,
    codec: Codec,
    web: Option<wtransport::Connection>,
) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let name: String = name.trim().chars().take(32).collect();
    anyhow::ensure!(!name.is_empty(), "empty name");

    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMsg>();
    let session = state.add_session(name.clone(), tx.clone());
    info!("{peer}: {name} logged in as #{} ({})", session.id, if web.is_some() { "web" } else { "native" });

    // Browser voice arrives as datagrams on the same connection.
    let voice_task = web.map(|conn| {
        let _ = session.web.set(conn.clone());
        tokio::spawn(web::voice_loop(state.clone(), session.clone(), conn))
    });

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let Ok(frame) = encode_frame_with(codec, &msg) else { continue };
            if wr.write_all(&frame).await.is_err() {
                break;
            }
        }
    });

    let mut buf = Vec::new();
    let result: anyhow::Result<()> = async {
        loop {
            let mut len = [0u8; 4];
            rd.read_exact(&mut len).await?;
            let len = u32::from_le_bytes(len) as usize;
            anyhow::ensure!(len <= MAX_FRAME, "frame too large");
            buf.resize(len, 0);
            rd.read_exact(&mut buf).await?;
            match decode_body_with::<ClientMsg>(codec, &buf)? {
                ClientMsg::Join { channel } => state.move_user(&session, channel),
                ClientMsg::Chat { text } => {
                    if text.len() <= MAX_CHAT_LEN && !text.trim().is_empty() {
                        state.chat(&session, text);
                    }
                }
                ClientMsg::Ping(n) => {
                    let _ = tx.send(ServerMsg::Pong(n));
                }
            }
        }
    }
    .await;

    state.remove_session(&session);
    info!("{peer}: {} left", session.name);
    writer.abort();
    if let Some(t) = voice_task {
        t.abort();
    }
    result
}

#[allow(dead_code)]
fn _assert_send(_: &Session) {}
