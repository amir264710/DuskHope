//! End-to-end: real server process, two raw clients, chat + voice relay + replay protection.

use std::{
    io::{Read, Write},
    net::{TcpStream, UdpSocket},
    process::{Child, Command},
    time::Duration,
};

use duskhope_protocol::{
    decode_body, encode_frame, voice::VoiceCipher, ClientMsg, Hello, ServerMsg,
};

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

fn read_msg(s: &mut TcpStream) -> ServerMsg {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).unwrap();
    let mut buf = vec![0u8; u32::from_le_bytes(len) as usize];
    s.read_exact(&mut buf).unwrap();
    decode_body(&buf).unwrap()
}

struct Cl {
    tcp: TcpStream,
    udp: UdpSocket,
    id: u32,
    cipher: VoiceCipher,
}

fn login(port: u16, name: &str) -> Cl {
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    tcp.write_all(&encode_frame(&Hello::Control { name: name.into() }).unwrap()).unwrap();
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

#[test]
fn chat_and_voice() {
    let port = 47_878;
    let dir = std::env::temp_dir().join("duskhope-e2e-files");
    let _g = Guard(
        Command::new(env!("CARGO_BIN_EXE_duskhope-server"))
            .args(["--bind", &format!("127.0.0.1:{port}"), "--files-dir", dir.to_str().unwrap()])
            .spawn()
            .unwrap(),
    );
    std::thread::sleep(Duration::from_millis(500));

    let mut a = login(port, "alice");
    let mut b = login(port, "bob");

    // alice sees bob join
    assert!(matches!(read_msg(&mut a.tcp), ServerMsg::UserJoined(u) if u.name == "bob"));

    // Both in Lobby: voice from alice reaches bob, not alice.
    let mut pkt = Vec::new();
    a.cipher.seal_c2s(a.id, 10, b"frame-1", &mut pkt);
    a.udp.send(&pkt).unwrap();
    let mut buf = [0u8; 1500];
    let n = b.udp.recv(&mut buf).unwrap();
    let (sender, fseq, opus) = b.cipher.open_s2c(&mut buf[..n]).unwrap();
    assert_eq!((sender, fseq, opus), (a.id, 10, &b"frame-1"[..]));
    a.udp.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    assert!(a.udp.recv(&mut buf).is_err(), "sender must not hear itself");

    // Replay of the same packet is dropped.
    a.udp.send(&pkt).unwrap();
    b.udp.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    assert!(b.udp.recv(&mut buf).is_err(), "replayed packet must be dropped");

    // Forged packet (wrong key) is dropped.
    let evil = VoiceCipher::new(&[9; 32]);
    evil.seal_c2s(a.id, 99, b"evil", &mut pkt);
    a.udp.send(&pkt).unwrap();
    assert!(b.udp.recv(&mut buf).is_err(), "forged packet must be dropped");

    // After bob moves to another channel, alice's voice no longer reaches him.
    b.tcp.write_all(&encode_frame(&ClientMsg::Join { channel: 2 }).unwrap()).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    a.cipher.seal_c2s(a.id, 11, b"frame-2", &mut pkt);
    a.udp.send(&pkt).unwrap();
    assert!(b.udp.recv(&mut buf).is_err(), "other channel must not hear");

    // Chat is delivered per channel.
    a.tcp.write_all(&encode_frame(&ClientMsg::Chat { text: "hello".into() }).unwrap()).unwrap();
    loop {
        match read_msg(&mut a.tcp) {
            ServerMsg::Chat { text, .. } => {
                assert_eq!(text, "hello");
                break;
            }
            _ => continue,
        }
    }
}
