use std::{net::SocketAddr, sync::atomic::Ordering, sync::Arc};

use duskhope_protocol::voice::{VoiceCipher, MAX_PACKET};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tracing::{debug, info};

use crate::state::{Session, State};

fn bind(addr: SocketAddr, reuse_port: bool) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    if reuse_port {
        s.set_reuse_port(true)?;
    }
    let _ = reuse_port;
    // Big kernel buffers absorb bursts without drops.
    let _ = s.set_recv_buffer_size(4 << 20);
    let _ = s.set_send_buffer_size(4 << 20);
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    UdpSocket::from_std(s.into())
}

pub async fn spawn(state: Arc<State>, addr: SocketAddr, workers: usize) -> anyhow::Result<()> {
    // SO_REUSEPORT load-balancing across sockets is a Unix feature; Windows uses one socket.
    let workers = if cfg!(unix) { workers } else { 1 };
    for i in 0..workers {
        let sock = Arc::new(bind(addr, workers > 1)?);
        let _ = state.udp_tx.set(sock.clone());
        let state = state.clone();
        tokio::spawn(async move { run(state, sock, i).await });
    }
    info!("voice relay up on udp {addr} with {workers} worker(s)");
    Ok(())
}

async fn run(state: Arc<State>, sock: Arc<UdpSocket>, worker: usize) {
    let mut buf = [0u8; MAX_PACKET];
    let mut out = Vec::with_capacity(MAX_PACKET);
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(v) => v,
            Err(e) => {
                debug!("worker {worker}: recv error: {e}");
                continue;
            }
        };
        let pkt = &mut buf[..n];

        let Some(user) = VoiceCipher::peek_user(pkt) else { continue };
        let Some(sess) = state.session_by_id(user) else { continue };
        let Some((seq, opus)) = sess.cipher.open_c2s(pkt) else { continue };

        // Replay / reorder protection: sequence numbers must strictly increase.
        let prev = sess.last_seq.fetch_max(seq, Ordering::Relaxed);
        if seq <= prev {
            continue;
        }
        // Authenticated packet: (re)learn the client's NAT-mapped address.
        if *sess.udp_addr.read() != Some(from) {
            *sess.udp_addr.write() = Some(from);
        }
        if opus.is_empty() {
            // Keep-alive; also echo so the client can confirm the path works.
            let s = sess.out_seq.fetch_add(1, Ordering::Relaxed);
            sess.cipher.seal_s2c(s, 0, 0, &[], &mut out);
            let _ = sock.try_send_to(&out, from);
            continue;
        }

        forward(&state, &sock, &sess, seq, opus, &mut out);
    }
}

/// Fan one Opus frame out to every other member of the sender's channel, whatever transport
/// each member uses. Never blocks: a full buffer drops the frame instead of queueing it.
pub fn forward(state: &State, sock: &UdpSocket, sender: &Session, frame_seq: u64, opus: &[u8], out: &mut Vec<u8>) {
    let channel = sender.channel.load(Ordering::Relaxed);
    let mut web_pkt: Option<Vec<u8>> = None;
    state.for_each_peer(channel, sender.id, |peer| {
        if let Some(conn) = peer.web.get() {
            // Browser peer: [sender u32 le][frame_seq u32 le][opus]; built once per frame.
            let pkt = web_pkt.get_or_insert_with(|| {
                let mut v = Vec::with_capacity(8 + opus.len());
                v.extend_from_slice(&sender.id.to_le_bytes());
                v.extend_from_slice(&(frame_seq as u32).to_le_bytes());
                v.extend_from_slice(opus);
                v
            });
            let _ = conn.send_datagram(&pkt[..]);
            return;
        }
        let Some(addr) = *peer.udp_addr.read() else { return };
        let s = peer.out_seq.fetch_add(1, Ordering::Relaxed);
        peer.cipher.seal_s2c(s, sender.id, frame_seq, opus, out);
        let _ = sock.try_send_to(out, addr);
    });
}
