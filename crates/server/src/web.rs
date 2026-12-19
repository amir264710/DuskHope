//! Browser transport: WebTransport (HTTP/3 over QUIC).
//!
//! A browser opens one session and then
//! * a bidirectional stream carrying the same length-prefixed control frames as native clients,
//!   with JSON bodies ([`Codec::Json`]) so the page needs no binary codec; and
//! * QUIC datagrams for voice (unreliable, like our UDP path; QUIC already encrypts them):
//!   page -> server `[frame_seq u32 le][opus]`, server -> page `[sender u32 le][frame_seq u32 le][opus]`.
//!
//! Frames from a browser are forwarded to native peers re-sealed as normal UDP voice packets and
//! vice versa, so web and native users share channels.

use std::{net::SocketAddr, path::Path, sync::{atomic::Ordering, Arc}, time::Duration};

use duskhope_protocol::{decode_body_with, Codec, Hello, ServerMsg, encode_frame_with};
use tracing::{debug, info, warn};
use wtransport::{endpoint::IncomingSession, Endpoint, Identity, ServerConfig};

use crate::{
    password_ok, read_frame, control_session,
    state::{Session, State},
    voice,
};

pub async fn spawn(state: Arc<State>, bind: SocketAddr, cert: &Path, key: &Path, origins: Vec<String>) -> anyhow::Result<()> {
    let identity = Identity::load_pemfiles(cert, key).await?;
    let cfg = ServerConfig::builder()
        .with_bind_address(bind)
        .with_identity(identity)
        .keep_alive_interval(Some(Duration::from_secs(5)))
        .max_idle_timeout(Some(Duration::from_secs(30)))?
        .build();
    let ep = Endpoint::server(cfg)?;
    info!("web (WebTransport) listening on udp {bind}");
    let origins = Arc::new(origins);
    tokio::spawn(async move {
        loop {
            let incoming = ep.accept().await;
            let (state, origins) = (state.clone(), origins.clone());
            tokio::spawn(async move {
                if let Err(e) = handle(state, incoming, &origins).await {
                    // A browser tab closing is routine; only surface real failures.
                    let m = e.to_string();
                    if m.contains("connection lost") || m.contains("closed") || m.contains("reset") {
                        debug!("web session ended: {m}");
                    } else {
                        warn!("web session: {m}");
                    }
                }
            });
        }
    });
    Ok(())
}

async fn handle(state: Arc<State>, incoming: IncomingSession, origins: &[String]) -> anyhow::Result<()> {
    let req = incoming.await?;
    if !origins.is_empty() && !req.origin().is_some_and(|o| origins.iter().any(|a| a == o)) {
        let origin = req.origin().map(str::to_owned);
        req.forbidden().await;
        anyhow::bail!("origin {origin:?} not allowed");
    }
    let conn = req.accept().await?;
    let peer = conn.remote_address();
    let (mut send, mut recv) = tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await??;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), read_frame(&mut recv, &mut buf)).await??;
    match decode_body_with::<Hello>(Codec::Json, &buf)? {
        Hello::Control { name, password } => {
            if !password_ok(&state, &password) {
                let _ = send.write_all(&encode_frame_with(Codec::Json, &ServerMsg::Error("wrong password".into()))?).await;
                let _ = send.finish().await;
                anyhow::bail!("wrong password");
            }
            control_session(state, recv, send, peer, name, Codec::Json, Some(conn)).await
        }
        Hello::File(_) => anyhow::bail!("file transfer is not available over the web transport"),
    }
}

/// Receive a browser's voice datagrams and fan them out.
pub async fn voice_loop(state: Arc<State>, sess: Arc<Session>, conn: wtransport::Connection) {
    let Some(sock) = state.udp_tx.get().cloned() else { return };
    let mut out = Vec::with_capacity(1500);
    loop {
        let dg = match conn.receive_datagram().await {
            Ok(d) => d,
            Err(e) => {
                debug!("#{}: datagram loop ended: {e}", sess.id);
                return;
            }
        };
        let p = dg.payload();
        if p.len() <= 4 || p.len() > 1200 {
            continue;
        }
        let seq = u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as u64;
        // Keep the native replay counter consistent for the web sender's own frame numbering.
        sess.last_seq.fetch_max(seq, Ordering::Relaxed);
        voice::forward(&state, &sock, &sess, seq, &p[4..], &mut out);
    }
}
