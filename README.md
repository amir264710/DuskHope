# DuskHope

Low-latency voice (and later video) chat in Rust. Think TeamSpeak, built for performance.

## Layout

| crate | role |
|---|---|
| `crates/protocol` | wire formats: control frames (postcard), AEAD-encrypted UDP voice packets |
| `crates/server` | tokio server: SFU-style voice relay (no decode/mix), channels, chat, file transfer |
| `crates/client-core` | UI-free engine: cpal audio, Opus, jitter buffer, stereo mixer (3D hook), networking |
| `crates/client-app` | Windows (and dev-anywhere) egui desktop client |

## Run

```bash
cargo run --release -p duskhope-server            # listens on 0.0.0.0:7878 (tcp + udp)
cargo run --release -p duskhope-client-app        # connect to host:7878
```

Open UDP **and** TCP port 7878 on the server firewall. Push-to-talk: hold `` ` `` in the client window.

## Design notes

* Voice: Opus 48 kHz mono, 20 ms frames, 32 kbps VoIP mode with in-band FEC; VAD / PTT / open mic.
* Server forwards encrypted Opus frames per channel; per-session ChaCha20-Poly1305 keys, replay protection, nonce = packet counter.
* Receiver: per-speaker adaptive-free jitter buffer (40 ms), FEC/PLC on loss, constant-power stereo pan per speaker (`Client::set_spatial`) as the hook for 3D audio.
* Files use a separate TCP connection per transfer so they never stall voice or chat.

## Roadmap

1. **Now:** voice, chat, file sharing, Windows client.
2. Security: TLS (rustls) on the control plane (voice key is currently sent in clear over TCP), accounts/permissions.
3. Video (hardware H.264/AV1, simulcast through the same relay).
4. Soundboard, music bot, 3D audio (HRTF).
5. Global push-to-talk hotkeys, jitter-buffer adaptation, `recvmmsg`/io_uring server path.
6. Web (PWA, needs WebTransport/WebRTC gateway), then iOS/Android reusing `client-core`.
