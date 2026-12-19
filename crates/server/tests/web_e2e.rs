//! Browser path end to end, with a real WebTransport client standing in for the page:
//! JSON control stream + datagram voice, bridged to a native UDP client in the same channel.

mod common;
use common::*;

use std::{io::Write, process::Command, time::Duration};

use duskhope_protocol::{decode_body_with, encode_frame, encode_frame_with, ClientMsg, Codec, Hello, ServerMsg};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wtransport::{ClientConfig, Endpoint};

struct Web {
    send: wtransport::SendStream,
    recv: wtransport::RecvStream,
    conn: wtransport::Connection,
    id: u32,
}

async fn read_json(recv: &mut wtransport::RecvStream) -> ServerMsg {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.unwrap();
    let mut buf = vec![0u8; u32::from_le_bytes(len) as usize];
    recv.read_exact(&mut buf).await.unwrap();
    decode_body_with(Codec::Json, &buf).unwrap()
}

async fn web_login(port: u16, name: &str, password: &str) -> Result<Web, String> {
    let cfg = ClientConfig::builder().with_bind_default().with_no_cert_validation().build();
    let ep = Endpoint::client(cfg).unwrap();
    let conn = ep.connect(format!("https://127.0.0.1:{port}")).await.map_err(|e| e.to_string())?;
    let (mut send, mut recv) = conn.open_bi().await.unwrap().await.unwrap();
    let hello = Hello::Control { name: name.into(), password: password.into() };
    send.write_all(&encode_frame_with(Codec::Json, &hello).unwrap()).await.unwrap();
    match read_json(&mut recv).await {
        ServerMsg::Welcome { user, .. } => Ok(Web { send, recv, conn, id: user }),
        ServerMsg::Error(e) => Err(e),
        m => panic!("unexpected {m:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_and_native_share_a_channel() {
    let (port, wport) = (47_880u16, 47_881u16);
    let dir = std::env::temp_dir().join("duskhope-web-e2e");
    let _g = Guard(
        Command::new(env!("CARGO_BIN_EXE_duskhope-server"))
            .args([
                "--bind", &format!("127.0.0.1:{port}"),
                "--web-bind", &format!("127.0.0.1:{wport}"),
                "--files-dir", dir.to_str().unwrap(),
                "--tls-dir", dir.join("tls").to_str().unwrap(),
                "--password", "pw",
            ])
            .spawn()
            .unwrap(),
    );
    tokio::time::sleep(Duration::from_millis(800)).await;

    // Wrong password is refused over the web transport too.
    assert_eq!(web_login(wport, "mallory", "nope").await.err().as_deref(), Some("wrong password"));

    let mut w = web_login(wport, "webby", "pw").await.unwrap();

    // Native client (password-protected server: use the raw helper with the password).
    let mut tcp = tls_connect(port);
    tcp.write_all(&encode_frame(&Hello::Control { name: "nat".into(), password: "pw".into() }).unwrap()).unwrap();
    let ServerMsg::Welcome { user: nid, voice_key, .. } = read_msg(&mut tcp) else { panic!() };
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.connect(("127.0.0.1", port)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let cipher = duskhope_protocol::voice::VoiceCipher::new(&voice_key);
    let mut pkt = Vec::new();
    cipher.seal_c2s(nid, 1, &[], &mut pkt);
    udp.send(&pkt).unwrap();
    let mut buf = [0u8; 1500];
    let n = udp.recv(&mut buf).unwrap();
    assert!(cipher.open_s2c(&mut buf[..n]).is_some());

    // The web user saw the native user join.
    assert!(matches!(read_json(&mut w.recv).await, ServerMsg::UserJoined(u) if u.name == "nat"));

    // web -> native: datagram [frame_seq u32][opus] arrives as an AEAD-sealed UDP packet.
    let mut dg = 7u32.to_le_bytes().to_vec();
    dg.extend_from_slice(b"from-web");
    w.conn.send_datagram(dg).unwrap();
    let n = udp.recv(&mut buf).unwrap();
    let (sender, fseq, opus) = cipher.open_s2c(&mut buf[..n]).unwrap();
    assert_eq!((sender, fseq, opus), (w.id, 7, &b"from-web"[..]));

    // native -> web: UDP packet arrives as a datagram [sender u32][frame_seq u32][opus].
    cipher.seal_c2s(nid, 5, b"from-native", &mut pkt);
    udp.send(&pkt).unwrap();
    let d = tokio::time::timeout(Duration::from_secs(2), w.conn.receive_datagram()).await.unwrap().unwrap();
    let p = d.payload();
    assert_eq!(u32::from_le_bytes(p[0..4].try_into().unwrap()), nid);
    assert_eq!(u32::from_le_bytes(p[4..8].try_into().unwrap()), 5);
    assert_eq!(&p[8..], b"from-native");

    // The sender never hears itself.
    udp.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    assert!(udp.recv(&mut buf).is_err());

    // Chat from the browser reaches the native client (postcard side), and back (JSON side).
    w.send.write_all(&encode_frame_with(Codec::Json, &ClientMsg::Chat { text: "hi from web".into() }).unwrap()).await.unwrap();
    tcp.get_mut().set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    loop {
        if let ServerMsg::Chat { text, from, .. } = read_msg(&mut tcp) {
            assert_eq!((text.as_str(), from), ("hi from web", w.id));
            break;
        }
    }
    tcp.write_all(&encode_frame(&ClientMsg::Chat { text: "hi from native".into() }).unwrap()).unwrap();
    loop {
        // (chat is echoed to the sender too, so skip our own message)
        if let ServerMsg::Chat { text, from, .. } = read_json(&mut w.recv).await {
            if from == w.id {
                continue;
            }
            assert_eq!((text.as_str(), from), ("hi from native", nid));
            break;
        }
    }

    // Closing the browser connection removes the session for everyone else.
    w.conn.close(0u32.into(), b"bye");
    loop {
        if let ServerMsg::UserLeft(u) = read_msg(&mut tcp) {
            assert_eq!(u, w.id);
            break;
        }
    }
}
