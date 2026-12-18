//! TeamSpeak 3 backend (via `tsclientlib`): connects as a normal TS3 client, mapping
//! channels/clients/chat onto the same events the DuskHope backend emits, and plugging
//! into the shared audio engine (capture → Opus → TS, TS → jitter buffer → mixer).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crossbeam_channel::Sender;
use futures::StreamExt;
use parking_lot::Mutex;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tsclientlib::{
    data, events::Event as TsEvent, prelude::*, ChannelId as TsChannelId,
    Connection, DisconnectOptions, Identity, MessageTarget, StreamItem,
};
use tsproto_packets::packets::{AudioData, CodecType, OutAudio};

use crate::{mixer::Mixer, ChannelNode, Event, Shared, UserInfo, Welcome};

pub struct TsParams {
    pub address: String,
    pub nickname: String,
    pub password: String,
    pub identity_path: PathBuf,
}

pub enum TsCmd {
    Join(u32),
    Chat(String),
    Voice(Vec<u8>),
    VoiceEnd,
}

pub fn identity_path() -> PathBuf {
    if let Some(p) = std::env::var_os("DUSKHOPE_TS_IDENTITY") {
        return PathBuf::from(p);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("DuskHope").join("ts_identity.json")
}

/// The identity is a private key: owner-only permissions where the OS supports it.
fn write_private(path: &PathBuf, data: &[u8]) {
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path) {
            let _ = f.write_all(data);
        }
    }
    #[cfg(not(unix))]
    let _ = std::fs::write(path, data);
}

/// One identity per install: servers remember it (permissions, bans, "recognised" status).
fn load_identity(path: &PathBuf) -> Identity {
    if let Some(id) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Identity>(&t).ok()) {
        return id;
    }
    let id = Identity::create();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(t) = serde_json::to_string(&id) {
        write_private(path, t.as_bytes());
    }
    id
}

pub(crate) fn start(
    p: TsParams,
    mixer: Arc<Mutex<Mixer>>,
    shared: Arc<Shared>,
    ev: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> anyhow::Result<(Welcome, UnboundedSender<TsCmd>)> {
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<Welcome, String>>();
    thread::Builder::new().name("teamspeak".into()).spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };
        rt.block_on(run(p, mixer, shared, ev, wake, cmd_rx, ready_tx));
    })?;
    match ready_rx.recv_timeout(Duration::from_secs(90)) {
        Ok(Ok(w)) => Ok((w, cmd_tx)),
        Ok(Err(e)) => anyhow::bail!("{e}"),
        Err(_) => anyhow::bail!("TeamSpeak connection timed out"),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Channels as a depth-annotated tree in the server's own order.
fn snapshot(st: &data::Connection) -> (Vec<ChannelNode>, Vec<UserInfo>) {
    fn walk(st: &data::Connection, parent: TsChannelId, depth: u8, out: &mut Vec<ChannelNode>) {
        let mut kids: Vec<&data::Channel> = st.channels.values().filter(|c| c.parent == parent).collect();
        // `order` is the id of the sibling above (0 = first): follow that linked list.
        let mut sorted = Vec::with_capacity(kids.len());
        let mut prev = TsChannelId(0);
        while let Some(i) = kids.iter().position(|c| c.order == prev) {
            let c = kids.remove(i);
            prev = c.id;
            sorted.push(c);
        }
        sorted.extend(kids); // anything the list walk missed
        for c in sorted {
            out.push(ChannelNode { id: c.id.0 as u32, name: c.name.clone(), depth });
            if depth < 8 {
                walk(st, c.id, depth + 1, out);
            }
        }
    }
    let mut channels = Vec::new();
    walk(st, TsChannelId(0), 0, &mut channels);
    let users = st
        .clients
        .values()
        // Hide ServerQuery bots (e.g. the "serveradmin" query login): they are not people.
        .filter(|c| !matches!(c.client_type, tsclientlib::ClientType::Query { .. }))
        .map(|c| UserInfo { id: c.id.0 as u32, name: c.name.clone(), channel: c.channel.0 as u32 })
        .collect();
    (channels, users)
}

async fn run(
    p: TsParams,
    mixer: Arc<Mutex<Mixer>>,
    shared: Arc<Shared>,
    ev: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
    mut cmds: UnboundedReceiver<TsCmd>,
    ready: std::sync::mpsc::Sender<Result<Welcome, String>>,
) {
    let identity = load_identity(&p.identity_path);
    let mut opts = Connection::build(p.address.clone()).name(p.nickname.clone()).identity(identity);
    if !p.password.is_empty() {
        opts = opts.password(p.password.clone());
    }
    let mut con = match opts.connect() {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(format!("{e}")));
            return;
        }
    };

    // Connected once the first book events arrive.
    loop {
        match tokio::time::timeout(Duration::from_secs(60), con.events().next()).await {
            Ok(Some(Ok(StreamItem::BookEvents(_)))) => break,
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(e))) => {
                let _ = ready.send(Err(format!("{e}")));
                return;
            }
            Ok(None) => {
                let _ = ready.send(Err("connection closed".into()));
                return;
            }
            Err(_) => {
                let _ = ready.send(Err("timed out waiting for the server".into()));
                return;
            }
        }
    }
    let welcome = match con.get_state() {
        Ok(st) => {
            let (channels, users) = snapshot(st);
            Welcome { user: st.own_client.0 as u32, channels, users, files: Vec::new() }
        }
        Err(e) => {
            let _ = ready.send(Err(format!("{e}")));
            return;
        }
    };
    let me = welcome.user;
    shared.udp_ok.store(true, Ordering::Relaxed);
    let _ = ready.send(Ok(welcome));

    let emit = |e: Event| {
        let _ = ev.send(e);
        wake();
    };
    let mut voice_id: u16 = 0;
    // Per speaker: last raw 16-bit packet id and its unwrapped 64-bit counterpart.
    let mut unwrap: HashMap<u16, (u16, u64)> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(200));

    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        enum Next {
            Item(Option<Result<StreamItem, tsclientlib::Error>>),
            Cmd(Option<TsCmd>),
            Tick,
        }
        let next = {
            let events = con.events();
            tokio::pin!(events);
            tokio::select! {
                it = events.next() => Next::Item(it),
                c = cmds.recv() => Next::Cmd(c),
                _ = tick.tick() => Next::Tick,
            }
        };
        match next {
            Next::Tick => {}
            Next::Cmd(None) => break,
            Next::Cmd(Some(TsCmd::Voice(opus))) => {
                voice_id = voice_id.wrapping_add(1);
                let pkt = OutAudio::new(&AudioData::C2S { id: voice_id, codec: CodecType::OpusVoice, data: &opus });
                let _ = con.send_audio(pkt);
            }
            Next::Cmd(Some(TsCmd::VoiceEnd)) => {
                voice_id = voice_id.wrapping_add(1);
                let pkt = OutAudio::new(&AudioData::C2S { id: voice_id, codec: CodecType::OpusVoice, data: &[] });
                let _ = con.send_audio(pkt);
            }
            Next::Cmd(Some(TsCmd::Join(ch))) => {
                let cmd = con.get_state().ok().and_then(|st| {
                    let me = st.clients.get(&st.own_client)?;
                    Some(me.client_move(TsChannelId(ch as u64)).to_packet())
                });
                if let Some(cmd) = cmd {
                    if let Err(e) = cmd.send(&mut con) {
                        emit(Event::ServerError(format!("could not switch channel: {e}")));
                    }
                }
            }
            Next::Cmd(Some(TsCmd::Chat(text))) => {
                let (cmd, channel) = match con.get_state() {
                    Ok(st) => (
                        Some(st.send_message(MessageTarget::Channel, &text)),
                        st.clients.get(&st.own_client).map_or(0, |c| c.channel.0 as u32),
                    ),
                    Err(_) => (None, 0),
                };
                if let Some(cmd) = cmd {
                    match cmd.send(&mut con) {
                        // The server does not echo our own messages back.
                        Ok(()) => emit(Event::Chat { from: me, channel, text, ts_ms: now_ms() }),
                        Err(e) => emit(Event::ServerError(format!("message not sent: {e}"))),
                    }
                }
            }
            Next::Item(None) => {
                emit(Event::Disconnected("connection closed".into()));
                return;
            }
            Next::Item(Some(Err(e))) => {
                emit(Event::Disconnected(format!("{e}")));
                return;
            }
            Next::Item(Some(Ok(item))) => match item {
                StreamItem::Audio(buf) => {
                    if shared.deafened.load(Ordering::Relaxed) {
                        continue;
                    }
                    if let AudioData::S2C { id, from, codec, data } = buf.data().data() {
                        if data.is_empty() || !matches!(codec, CodecType::OpusVoice | CodecType::OpusMusic) {
                            continue;
                        }
                        let seq = match unwrap.get(from) {
                            Some(&(last, base)) => (base as i64 + id.wrapping_sub(last) as i16 as i64).max(0) as u64,
                            None => 1_000_000 + *id as u64,
                        };
                        unwrap.insert(*from, (*id, seq));
                        mixer.lock().push(*from as u32, seq, data);
                    }
                }
                StreamItem::BookEvents(events) => {
                    let mut changed = false;
                    let mut msgs = Vec::new();
                    for e in &events {
                        match e {
                            TsEvent::Message { target, invoker, message } => {
                                if invoker.id.0 as u32 == me {
                                    continue;
                                }
                                let prefix = match target {
                                    MessageTarget::Server => "[server] ",
                                    MessageTarget::Client(_) => "[private] ",
                                    _ => "",
                                };
                                msgs.push((invoker.id.0 as u32, format!("{prefix}{message}")));
                            }
                            _ => changed = true,
                        }
                    }
                    if let Ok(st) = con.get_state() {
                        if changed {
                            let (channels, users) = snapshot(st);
                            emit(Event::Snapshot { channels, users });
                        }
                        let my_channel = st.clients.get(&st.own_client).map_or(0, |c| c.channel.0 as u32);
                        for (from, text) in msgs {
                            let channel = st.clients.get(&tsclientlib::ClientId(from as u16)).map_or(my_channel, |c| c.channel.0 as u32);
                            emit(Event::Chat { from, channel, text, ts_ms: now_ms() });
                        }
                    }
                }
                StreamItem::DisconnectedTemporarily(_) => {
                    emit(Event::ServerError("connection lost, reconnecting…".into()));
                }
                _ => {}
            },
        }
    }

    // Leave politely, but never hang the shutdown.
    if con.disconnect(DisconnectOptions::new()).is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(2), con.events().for_each(|_| async {})).await;
    }
}
