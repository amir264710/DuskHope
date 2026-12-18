//! DuskHope client engine: no UI code, so the same core can back the Windows app now and
//! web/mobile front-ends later.

mod audio;
mod mixer;
mod tls;
mod ts;

pub use tls::TlsTrust;

use std::{
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, Context};
use crossbeam_channel::{Receiver, Sender};
use duskhope_protocol::{
    decode_body, encode_frame,
    voice::{VoiceCipher, MAX_PACKET},
    ClientMsg, FileReq, FileResp, Hello, ServerMsg, FRAME_SAMPLES, MAX_FRAME,
};
use parking_lot::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc::{unbounded_channel, UnboundedSender},
};

pub use duskhope_protocol::{ChannelId, ChannelInfo, FileId, FileInfo, UserId, UserInfo};

use mixer::Mixer;

/// A channel in display order; `depth` is its nesting level (TeamSpeak has sub-channels).
#[derive(Debug, Clone)]
pub struct ChannelNode {
    pub id: ChannelId,
    pub name: String,
    pub depth: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerKind {
    Dusk,
    TeamSpeak,
}

#[derive(Debug, Clone)]
pub struct Welcome {
    pub user: UserId,
    pub channels: Vec<ChannelNode>,
    pub users: Vec<UserInfo>,
    pub files: Vec<FileInfo>,
}

#[derive(Debug, Clone)]
pub struct Transfer {
    pub name: String,
    pub upload: bool,
    pub done: u64,
    pub total: u64,
    pub finished: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Full channel/user state (TeamSpeak sends these instead of incremental events).
    Snapshot { channels: Vec<ChannelNode>, users: Vec<UserInfo> },
    UserJoined(UserInfo),
    UserLeft(UserId),
    UserMoved { user: UserId, channel: ChannelId },
    Chat { from: UserId, channel: ChannelId, text: String, ts_ms: u64 },
    FileShared(FileInfo),
    Transfer(Transfer),
    /// Control-channel round trip time.
    Rtt(Duration),
    ServerError(String),
    Disconnected(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MicMode {
    /// Always transmit.
    Open = 0,
    /// Voice activity detection.
    Vad = 1,
    /// Push to talk.
    Ptt = 2,
}

struct Shared {
    mode: AtomicU8,
    ptt: AtomicBool,
    muted: AtomicBool,
    deafened: Arc<AtomicBool>,
    /// f32 bits: linear RMS of the last captured frame.
    level: AtomicU32,
    /// f32 bits: VAD threshold (linear RMS).
    vad_threshold: AtomicU32,
    transmitting: AtomicBool,
    udp_ok: AtomicBool,
    stop: AtomicBool,
}

struct DuskNet {
    rt: tokio::runtime::Runtime,
    ctrl: UnboundedSender<ClientMsg>,
    server: SocketAddr,
    connector: tokio_rustls::TlsConnector,
    server_name: rustls::pki_types::ServerName<'static>,
    file_token: [u8; 16],
}

enum Net {
    Dusk(DuskNet),
    Ts(UnboundedSender<ts::TsCmd>),
}

pub struct Client {
    net: Net,
    shared: Arc<Shared>,
    mixer: Arc<Mutex<Mixer>>,
    pub kind: ServerKind,
    pub tls_trust: TlsTrust,
    pub welcome: Welcome,
    events: Receiver<Event>,
    audio_errors: Arc<Mutex<Vec<String>>>,
}

fn unsupported_transfer(tx: Sender<Transfer>, rx: Receiver<Transfer>, upload: bool) -> Receiver<Transfer> {
    let _ = tx.send(Transfer {
        name: String::new(),
        upload,
        done: 0,
        total: 0,
        finished: true,
        error: Some("file sharing is not supported on TeamSpeak servers yet".into()),
    });
    rx
}

fn new_shared() -> Arc<Shared> {
    Arc::new(Shared {
        mode: AtomicU8::new(MicMode::Vad as u8),
        ptt: AtomicBool::new(false),
        muted: AtomicBool::new(false),
        deafened: Arc::new(AtomicBool::new(false)),
        level: AtomicU32::new(0),
        vad_threshold: AtomicU32::new(0.015f32.to_bits()),
        transmitting: AtomicBool::new(false),
        udp_ok: AtomicBool::new(false),
        stop: AtomicBool::new(false),
    })
}

/// How encoded voice leaves the machine; the backend decides (encrypted UDP, TeamSpeak, …).
struct VoiceSink {
    send: Box<dyn FnMut(u64, &[u8]) + Send>,
    keepalive: Option<Box<dyn FnMut(u64) + Send>>,
    end_talk: Box<dyn FnMut() + Send>,
}

/// Start the encoder thread and open the audio devices (on their own thread, which owns
/// the non-Send cpal streams, so a slow device or permission prompt never blocks the UI).
fn start_voice(
    shared: &Arc<Shared>,
    mixer: &Arc<Mutex<Mixer>>,
    sink: VoiceSink,
) -> anyhow::Result<Arc<Mutex<Vec<String>>>> {
    let (frame_tx, frame_rx): (Sender<Vec<f32>>, Receiver<Vec<f32>>) = crossbeam_channel::bounded(16);
    {
        let shared = shared.clone();
        thread::Builder::new().name("voice-tx".into()).spawn(move || encode_loop(frame_rx, sink, shared))?;
    }
    let audio_errors = Arc::new(Mutex::new(Vec::new()));
    {
        let (errs, mixer, shared) = (audio_errors.clone(), mixer.clone(), shared.clone());
        thread::Builder::new().name("audio-init".into()).spawn(move || {
            let _capture = audio::start_capture(frame_tx)
                .map_err(|e| errs.lock().push(format!("microphone: {e}")))
                .ok();
            let _playback = audio::start_playback(mixer, shared.deafened.clone())
                .map_err(|e| errs.lock().push(format!("speakers: {e}")))
                .ok();
            while !shared.stop.load(Ordering::Relaxed) {
                thread::park_timeout(Duration::from_millis(250));
            }
        })?;
    }
    Ok(audio_errors)
}

fn rms(frame: &[f32]) -> f32 {
    (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt()
}

impl Client {
    /// Connect, log in and start audio. `wake` is invoked whenever an event is queued
    /// (use it to request a UI repaint).
    pub fn connect(
        addr: &str,
        name: &str,
        password: &str,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let server = addr
            .to_socket_addrs()
            .or_else(|_| format!("{addr}:{}", duskhope_protocol::DEFAULT_PORT).to_socket_addrs())
            .context("bad server address")?
            .next()
            .context("server address did not resolve")?;

        let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h).trim_matches(['[', ']']).to_string();
        let server_name = rustls::pki_types::ServerName::try_from(host.clone()).context("bad host name")?;
        let (connector, trust) = tls::connector(&server.to_string(), tls::known_hosts_path())?;

        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let (ev_tx, ev_rx) = crossbeam_channel::unbounded::<Event>();
        let wake = Arc::new(wake);

        let (ctrl_tx, mut ctrl_rx) = unbounded_channel::<ClientMsg>();
        let (welcome, voice_key, file_token, mut rd, mut wr) = rt.block_on(async {
            let sock = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(server))
                .await
                .context("connect timed out")??;
            sock.set_nodelay(true)?;
            let sock = tokio::time::timeout(Duration::from_secs(10), connector.connect(server_name.clone(), sock))
                .await
                .context("TLS handshake timed out")?
                .map_err(|e| anyhow::anyhow!("TLS: {e}"))?;
            let (mut rd, mut wr) = tokio::io::split(sock);
            wr.write_all(&encode_frame(&Hello::Control { name: name.to_string(), password: password.to_string() })?).await?;
            let msg = tokio::time::timeout(Duration::from_secs(5), read_msg::<ServerMsg>(&mut rd))
                .await
                .context("login timed out")??;
            match msg {
                ServerMsg::Welcome { user, voice_key, file_token, channels, users, files } => Ok((
                    Welcome {
                        user,
                        channels: channels.into_iter().map(|c| ChannelNode { id: c.id, name: c.name, depth: 0 }).collect(),
                        users,
                        files,
                    },
                    voice_key,
                    file_token,
                    rd,
                    wr,
                )),
                ServerMsg::Error(e) => bail!("server refused login: {e}"),
                _ => bail!("unexpected reply to login"),
            }
        })?;

        // Control plane tasks.
        {
            let ev = ev_tx.clone();
            let wake2 = wake.clone();
            rt.spawn(async move {
                let reason = loop {
                    match read_msg::<ServerMsg>(&mut rd).await {
                        Ok(m) => {
                            let e = match m {
                                ServerMsg::UserJoined(u) => Event::UserJoined(u),
                                ServerMsg::UserLeft(u) => Event::UserLeft(u),
                                ServerMsg::UserMoved { user, channel } => Event::UserMoved { user, channel },
                                ServerMsg::Chat { from, channel, text, ts_ms } => {
                                    Event::Chat { from, channel, text, ts_ms }
                                }
                                ServerMsg::FileShared(f) => Event::FileShared(f),
                                ServerMsg::Pong(sent) => {
                                    Event::Rtt(Duration::from_micros(now_us().saturating_sub(sent)))
                                }
                                ServerMsg::Error(e) => Event::ServerError(e),
                                ServerMsg::Welcome { .. } => continue,
                            };
                            let _ = ev.send(e);
                            wake2();
                        }
                        Err(e) => break e.to_string(),
                    }
                };
                let _ = ev.send(Event::Disconnected(reason));
                wake2();
            });
            let ctrl_tx2 = ctrl_tx.clone();
            rt.spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(3));
                loop {
                    tokio::select! {
                        Some(m) = ctrl_rx.recv() => {
                            let Ok(f) = encode_frame(&m) else { continue };
                            if wr.write_all(&f).await.is_err() { break; }
                        }
                        _ = tick.tick() => { let _ = ctrl_tx2.send(ClientMsg::Ping(now_us())); }
                        else => break,
                    }
                }
            });
        }

        // Voice plane.
        let shared = new_shared();
        let mixer = Arc::new(Mutex::new(Mixer::default()));
        let cipher = VoiceCipher::new(&voice_key);

        let udp = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        udp.connect(server)?;
        udp.set_read_timeout(Some(Duration::from_millis(250)))?;

        // Receive thread: decrypt and hand to the jitter buffers.
        {
            let udp = udp.try_clone()?;
            let (shared, mixer, cipher) = (shared.clone(), mixer.clone(), cipher.clone());
            thread::Builder::new().name("voice-rx".into()).spawn(move || {
                let mut buf = [0u8; MAX_PACKET];
                while !shared.stop.load(Ordering::Relaxed) {
                    let Ok(n) = udp.recv(&mut buf) else { continue };
                    let Some((sender, seq, opus)) = cipher.open_s2c(&mut buf[..n]) else { continue };
                    if opus.is_empty() {
                        shared.udp_ok.store(true, Ordering::Relaxed);
                    } else if !shared.deafened.load(Ordering::Relaxed) {
                        mixer.lock().push(sender, seq, opus);
                    }
                }
            })?;
        }

        // Encode/send thread: seal each Opus frame and fire it over UDP.
        let user = welcome.user;
        let (c1, u1) = (cipher.clone(), udp.try_clone()?);
        let mut pkt = Vec::with_capacity(MAX_PACKET);
        let mut pkt2 = Vec::with_capacity(MAX_PACKET);
        let sink = VoiceSink {
            send: Box::new(move |seq, opus| {
                c1.seal_c2s(user, seq, opus, &mut pkt);
                let _ = u1.send(&pkt);
            }),
            // Keep-alive / UDP hole punching, also the initial hello.
            keepalive: Some(Box::new(move |seq| {
                cipher.seal_c2s(user, seq, &[], &mut pkt2);
                let _ = udp.send(&pkt2);
            })),
            end_talk: Box::new(|| {}),
        };
        let audio_errors = start_voice(&shared, &mixer, sink)?;

        let tls_trust = trust.lock().clone();
        Ok(Self {
            net: Net::Dusk(DuskNet { rt, ctrl: ctrl_tx, server, connector, server_name, file_token }),
            kind: ServerKind::Dusk,
            shared,
            mixer,
            tls_trust,
            welcome,
            events: ev_rx,
            audio_errors,
        })
    }

    /// Connect to a TeamSpeak 3 server as a regular TS3 client.
    pub fn connect_teamspeak(
        addr: &str,
        nickname: &str,
        password: &str,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let (ev_tx, ev_rx) = crossbeam_channel::unbounded::<Event>();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let shared = new_shared();
        let mixer = Arc::new(Mutex::new(Mixer::default()));
        let params = ts::TsParams {
            address: addr.to_string(),
            nickname: nickname.to_string(),
            password: password.to_string(),
            identity_path: ts::identity_path(),
        };
        let (welcome, cmd_tx) = ts::start(params, mixer.clone(), shared.clone(), ev_tx, wake)?;
        let (tx1, tx2) = (cmd_tx.clone(), cmd_tx.clone());
        let sink = VoiceSink {
            send: Box::new(move |_, opus| {
                let _ = tx1.send(ts::TsCmd::Voice(opus.to_vec()));
            }),
            keepalive: None,
            end_talk: Box::new(move || {
                let _ = tx2.send(ts::TsCmd::VoiceEnd);
            }),
        };
        let audio_errors = start_voice(&shared, &mixer, sink)?;
        Ok(Self {
            net: Net::Ts(cmd_tx),
            kind: ServerKind::TeamSpeak,
            shared,
            mixer,
            tls_trust: TlsTrust::Unknown,
            welcome,
            events: ev_rx,
            audio_errors,
        })
    }

    /// Problems opening the microphone or speakers (filled in asynchronously).
    pub fn audio_errors(&self) -> Vec<String> {
        self.audio_errors.lock().clone()
    }

    pub fn poll_events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }

    pub fn join_channel(&self, channel: ChannelId) {
        match &self.net {
            Net::Dusk(n) => {
                let _ = n.ctrl.send(ClientMsg::Join { channel });
            }
            Net::Ts(tx) => {
                let _ = tx.send(ts::TsCmd::Join(channel));
            }
        }
    }

    pub fn send_chat(&self, text: String) {
        match &self.net {
            Net::Dusk(n) => {
                let _ = n.ctrl.send(ClientMsg::Chat { text });
            }
            Net::Ts(tx) => {
                let _ = tx.send(ts::TsCmd::Chat(text));
            }
        }
    }

    /// Whether this server supports file sharing (DuskHope does, TeamSpeak is not wired up yet).
    pub fn supports_files(&self) -> bool {
        self.kind == ServerKind::Dusk
    }

    pub fn set_mode(&self, m: MicMode) {
        self.shared.mode.store(m as u8, Ordering::Relaxed);
    }
    pub fn mode(&self) -> MicMode {
        match self.shared.mode.load(Ordering::Relaxed) {
            0 => MicMode::Open,
            1 => MicMode::Vad,
            _ => MicMode::Ptt,
        }
    }
    pub fn set_ptt(&self, down: bool) {
        self.shared.ptt.store(down, Ordering::Relaxed);
    }
    pub fn set_muted(&self, v: bool) {
        self.shared.muted.store(v, Ordering::Relaxed);
    }
    pub fn muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }
    pub fn set_deafened(&self, v: bool) {
        self.shared.deafened.store(v, Ordering::Relaxed);
    }
    pub fn deafened(&self) -> bool {
        self.shared.deafened.load(Ordering::Relaxed)
    }
    pub fn set_vad_threshold(&self, rms: f32) {
        self.shared.vad_threshold.store(rms.to_bits(), Ordering::Relaxed);
    }
    pub fn vad_threshold(&self) -> f32 {
        f32::from_bits(self.shared.vad_threshold.load(Ordering::Relaxed))
    }
    /// Linear RMS of the microphone (0..1) for a level meter.
    pub fn input_level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(Ordering::Relaxed))
    }
    pub fn transmitting(&self) -> bool {
        self.shared.transmitting.load(Ordering::Relaxed)
    }
    /// True once the server has confirmed the UDP voice path.
    pub fn voice_connected(&self) -> bool {
        self.shared.udp_ok.load(Ordering::Relaxed)
    }
    pub fn speaking(&self) -> Vec<UserId> {
        self.mixer.lock().speaking()
    }
    /// Position a remote speaker: `pan` in -1..1, `gain` 0..4 (3D-audio hook).
    pub fn set_spatial(&self, user: UserId, pan: f32, gain: f32) {
        self.mixer.lock().set_spatial(user, pan, gain);
    }

    pub fn upload_file(&self, path: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Receiver<Transfer> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let Net::Dusk(n) = &self.net else { return unsupported_transfer(tx, rx, true) };
        let (server, token) = (n.server, n.file_token);
        let (conn, sn) = (n.connector.clone(), n.server_name.clone());
        n.rt.spawn(async move {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let res = upload(server, (&conn, sn), token, &path, &name, &tx, &wake).await;
            let _ = tx.send(Transfer {
                name,
                upload: true,
                done: 0,
                total: 0,
                finished: true,
                error: res.err().map(|e| e.to_string()),
            });
            wake();
        });
        rx
    }

    pub fn download_file(&self, file: FileInfo, dest: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Receiver<Transfer> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let Net::Dusk(n) = &self.net else { return unsupported_transfer(tx, rx, false) };
        let (server, token) = (n.server, n.file_token);
        let (conn, sn) = (n.connector.clone(), n.server_name.clone());
        n.rt.spawn(async move {
            let res = download(server, (&conn, sn), token, &file, &dest, &tx, &wake).await;
            let _ = tx.send(Transfer {
                name: file.name,
                upload: false,
                done: file.size,
                total: file.size,
                finished: true,
                error: res.err().map(|e| e.to_string()),
            });
            wake();
        });
        rx
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn now_us() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

async fn read_msg<T: serde::de::DeserializeOwned>(rd: &mut (impl AsyncReadExt + Unpin)) -> anyhow::Result<T> {
    let mut len = [0u8; 4];
    rd.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    anyhow::ensure!(len <= MAX_FRAME, "frame too large");
    let mut buf = vec![0u8; len];
    rd.read_exact(&mut buf).await?;
    Ok(decode_body(&buf)?)
}

fn encode_loop(frames: Receiver<Vec<f32>>, mut sink: VoiceSink, sh: Arc<Shared>) {
    let mut enc = audiopus::coder::Encoder::new(
        audiopus::SampleRate::Hz48000,
        audiopus::Channels::Mono,
        audiopus::Application::Voip,
    )
    .expect("opus encoder");
    let _ = enc.set_bitrate(audiopus::Bitrate::BitsPerSecond(32_000));
    let _ = enc.set_inband_fec(true);
    let _ = enc.set_packet_loss_perc(8);
    let _ = enc.set_complexity(7);

    let mut seq: u64 = 0;
    let mut opus_buf = [0u8; 400];
    let mut hangover = 0u32;
    let mut was_transmitting = false;
    let mut last_keepalive = Instant::now() - Duration::from_secs(10);

    while !sh.stop.load(Ordering::Relaxed) {
        let frame = match frames.recv_timeout(Duration::from_millis(100)) {
            Ok(f) => f,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Vec::new(),
            Err(_) => break,
        };

        let transmit = if frame.len() == FRAME_SAMPLES {
            let level = rms(&frame);
            sh.level.store(level.to_bits(), Ordering::Relaxed);
            let open = match sh.mode.load(Ordering::Relaxed) {
                0 => true,
                1 => {
                    if level > f32::from_bits(sh.vad_threshold.load(Ordering::Relaxed)) {
                        hangover = 15; // 300 ms tail so word endings are not clipped
                    }
                    let on = hangover > 0;
                    hangover = hangover.saturating_sub(1);
                    on
                }
                _ => sh.ptt.load(Ordering::Relaxed),
            };
            open && !sh.muted.load(Ordering::Relaxed)
        } else {
            false
        };
        sh.transmitting.store(transmit, Ordering::Relaxed);

        if transmit {
            seq += 1;
            if let Ok(n) = enc.encode_float(&frame, &mut opus_buf) {
                // Single-byte packets are Opus DTX/silence markers; empty ones mean keep-alive.
                if n > 1 {
                    (sink.send)(seq, &opus_buf[..n]);
                }
            }
        } else if frame.len() == FRAME_SAMPLES {
            seq += 1; // silent tick keeps receivers able to tell loss from silence
        }
        if was_transmitting && !transmit {
            (sink.end_talk)();
        }
        was_transmitting = transmit;

        if !transmit && last_keepalive.elapsed() >= Duration::from_secs(2) {
            if let Some(k) = sink.keepalive.as_mut() {
                seq += 1;
                k(seq);
            }
            last_keepalive = Instant::now();
        }
    }
}

async fn upload(
    server: SocketAddr,
    tls: (&tokio_rustls::TlsConnector, rustls::pki_types::ServerName<'static>),
    token: [u8; 16],
    path: &Path,
    name: &str,
    tx: &Sender<Transfer>,
    wake: &(impl Fn() + Send + Sync),
) -> anyhow::Result<()> {
    let mut f = tokio::fs::File::open(path).await?;
    let size = f.metadata().await?.len();
    let mut s = tls.0.connect(tls.1, TcpStream::connect(server).await?).await?;
    s.write_all(&encode_frame(&Hello::File(FileReq::Upload { token, name: name.into(), size }))?).await?;
    match read_msg::<FileResp>(&mut s).await? {
        FileResp::Ok { .. } => {}
        FileResp::Err(e) => bail!(e),
    }
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        s.write_all(&buf[..n]).await?;
        done += n as u64;
        let _ = tx.send(Transfer { name: name.into(), upload: true, done, total: size, finished: false, error: None });
        wake();
    }
    s.flush().await?;
    match read_msg::<FileResp>(&mut s).await? {
        FileResp::Ok { .. } => Ok(()),
        FileResp::Err(e) => bail!(e),
    }
}

async fn download(
    server: SocketAddr,
    tls: (&tokio_rustls::TlsConnector, rustls::pki_types::ServerName<'static>),
    token: [u8; 16],
    file: &FileInfo,
    dest: &Path,
    tx: &Sender<Transfer>,
    wake: &(impl Fn() + Send + Sync),
) -> anyhow::Result<()> {
    let mut s = tls.0.connect(tls.1, TcpStream::connect(server).await?).await?;
    s.write_all(&encode_frame(&Hello::File(FileReq::Download { token, id: file.id }))?).await?;
    let size = match read_msg::<FileResp>(&mut s).await? {
        FileResp::Ok { size } => size,
        FileResp::Err(e) => bail!(e),
    };
    let mut out = tokio::fs::File::create(dest).await?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    while done < size {
        let want = buf.len().min((size - done) as usize);
        let n = s.read(&mut buf[..want]).await?;
        anyhow::ensure!(n > 0, "connection closed early");
        out.write_all(&buf[..n]).await?;
        done += n as u64;
        let _ = tx.send(Transfer { name: file.name.clone(), upload: false, done, total: size, finished: false, error: None });
        wake();
    }
    out.flush().await?;
    Ok(())
}

/// Per-user config directory. `DUSKHOPE_CONFIG_DIR` overrides it (set on Android, where `dirs` has none).
pub fn config_dir() -> std::path::PathBuf {
    std::env::var_os("DUSKHOPE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("DuskHope")
}
