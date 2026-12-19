# DuskHope

**Downloads:** the newest build for every platform is on the [Releases page](../../releases/tag/latest).

Low-latency voice (and later video) chat in Rust. Think TeamSpeak, built for performance.

## Layout

| crate | role |
|---|---|
| `crates/protocol` | wire formats: control frames (postcard), AEAD-encrypted UDP voice packets |
| `crates/server` | tokio server: SFU-style voice relay (no decode/mix), channels, chat, file transfer |
| `crates/client-core` | UI-free engine: cpal audio, Opus, jitter buffer, stereo mixer (3D hook), networking |
| `crates/client-app` | egui client: Windows, Linux, macOS, Android |
| `web/` | Browser client (TypeScript PWA, WebTransport + WebCodecs Opus) |

## Run

**Server (Linux, Docker only):**

```bash
docker compose up -d --build        # host networking, port 7878 tcp+udp
```

Open TCP and UDP 7878 (and UDP 7879 for the web client) in the firewall. Without Docker: `cargo run --release -p duskhope-server` (Linux).
The server runs one UDP socket per CPU core (`SO_REUSEPORT`).

**Client (Windows and Linux):** download the artifact from CI, or `cargo run --release -p duskhope-client-app`
(build deps: ALSA, cmake, xkbcommon, wayland, GTK3 dev packages — e.g. Debian/Ubuntu `libasound2-dev cmake libxkbcommon-dev libwayland-dev libgtk-3-dev`, Fedora `alsa-lib-devel cmake libxkbcommon-devel wayland-devel gtk3-devel`, Arch `alsa-lib cmake libxkbcommon wayland gtk3`). Connect to `host:7878`.
Push-to-talk: hold `` ` `` in the client window.

## Web client (PWA)

`web/` is a small TypeScript app (about 14 KB of JS, no framework). Browsers cannot send raw UDP, so the server also
listens for **WebTransport** (HTTP/3 over QUIC) on **UDP 7879**: control + chat run on one bidirectional stream (JSON frames) and
voice runs as QUIC datagrams (unreliable and unordered, like the native UDP path, and encrypted by QUIC). Browser and
native users share the same channels; the server bridges the two voice formats.

* **Needs a CA-signed certificate** for the server's hostname: run with `--tls-cert/--tls-key` (e.g. Let's Encrypt) and open **UDP 7879**.
  A self-signed certificate is rejected by browsers. For local testing launch Chrome with
  `--ignore-certificate-errors-spki-list=<base64 sha256 of the cert's public key>`.
* Host the built files (`web/dist`, or `DuskHope-web.zip` from the Releases page) on any HTTPS site. Restrict which pages may connect with `--web-origin https://chat.example.com`.
* Browsers: Chrome/Edge and Firefox with WebTransport + WebCodecs audio. Safari's support is limited, so use the native apps there. The page shows a message when a feature is missing.
* Not in the web client yet: file sharing, TeamSpeak servers, per-speaker pan. Passwords are never stored in the browser.
* Disable with `--web-bind off`. Build and test: `cd web && npm ci && npm test && npm run build`.
  A real-browser end-to-end test (two Chrome pages against a running server, with a fake microphone) is `npm run e2e` (see `web/e2e/browser.mjs`).

## Server password

Set `DUSKHOPE_PASSWORD` (or `--password`) to require a password at login, e.g. in `docker-compose.yml`:
`environment: [DUSKHOPE_PASSWORD=your-secret]`. Clients save the password in the OS keychain
(Keychain / Credential Manager / Secret Service), never in a plain file.

## TeamSpeak servers

The client can also join a **TeamSpeak 3** server: pick *TeamSpeak* on the connect screen and enter
`host[:9987]`, a nickname and the server password if any. Channels (with sub-channels), users, channel chat
and voice work; file sharing and DuskHope-only features are not available there. It uses the unofficial
[`tsclientlib`](https://github.com/ReSpeak/tsclientlib) implementation, so a TeamSpeak update could break it.
A TeamSpeak identity is created on first use and stored next to the saved connections
(`ts_identity.json` in the config dir); servers that require a high identity security level may need it upgraded.

## TLS

Control and file connections run over TLS 1.2/1.3 (rustls); the per-session voice key is delivered inside it.

* **Self-hosted default:** the server generates a self-signed certificate in `--tls-dir` (`/data/tls` in Docker) and logs its SHA-256 fingerprint. Clients pin it on first use and refuse the connection if it ever changes (`known_hosts` in the client config dir).
* **Real certificate:** pass `--tls-cert fullchain.pem --tls-key privkey.pem` (e.g. Let's Encrypt). Clients then verify it against public CAs, no pinning needed.

## Design notes

* Voice: Opus 48 kHz mono, 20 ms frames, 32 kbps VoIP mode with in-band FEC; VAD / PTT / open mic.
* Server forwards encrypted Opus frames per channel; per-session ChaCha20-Poly1305 keys, replay protection, nonce = packet counter.
* Receiver: per-speaker adaptive-free jitter buffer (40 ms), FEC/PLC on loss, constant-power stereo pan per speaker (`Client::set_spatial`) as the hook for 3D audio.
* Files use a separate TCP connection per transfer so they never stall voice or chat.

## Roadmap

1. **Now:** voice, chat, file sharing, Windows client.
2. Security: accounts/permissions (TLS is done).
3. Video (hardware H.264/AV1, simulcast through the same relay).
4. Soundboard, music bot, 3D audio (HRTF).
5. Global push-to-talk hotkeys, jitter-buffer adaptation, `recvmmsg`/io_uring server path.
6. Web (PWA, needs WebTransport/WebRTC gateway), then iOS/Android reusing `client-core`.
