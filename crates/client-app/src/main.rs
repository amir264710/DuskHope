#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::collections::HashMap;

use crossbeam_channel::Receiver;
use duskhope_client_core::{
    ChannelId, Client, Event, FileInfo, MicMode, TlsTrust, Transfer, UserId, UserInfo,
};
use eframe::egui::{self, Color32, RichText};

struct ChatLine {
    from: String,
    text: String,
    ts_ms: u64,
    system: bool,
}

struct Session {
    client: Client,
    me: UserId,
    users: HashMap<UserId, UserInfo>,
    chat: HashMap<ChannelId, Vec<ChatLine>>,
    files: Vec<FileInfo>,
    transfers: Vec<(Receiver<Transfer>, Transfer)>,
    rtt_ms: Option<f32>,
    input: String,
    disconnected: Option<String>,
}

impl Session {
    fn name(&self, id: UserId) -> String {
        self.users.get(&id).map_or_else(|| format!("#{id}"), |u| u.name.clone())
    }
    fn my_channel(&self) -> ChannelId {
        self.users.get(&self.me).map_or(0, |u| u.channel)
    }
    fn system(&mut self, ch: ChannelId, text: String) {
        self.chat.entry(ch).or_default().push(ChatLine { from: String::new(), text, ts_ms: 0, system: true });
    }
}

#[derive(Default)]
struct App {
    server: String,
    name: String,
    error: Option<String>,
    session: Option<Session>,
}

impl App {
    fn connect(&mut self, ctx: &egui::Context) {
        let c = ctx.clone();
        match Client::connect(self.server.trim(), self.name.trim(), move || c.request_repaint()) {
            Ok(client) => {
                let w = client.welcome.clone();
                let mut s = Session {
                    me: w.user,
                    users: w.users.into_iter().map(|u| (u.id, u)).collect(),
                    files: w.files,
                    chat: HashMap::new(),
                    transfers: Vec::new(),
                    rtt_ms: None,
                    disconnected: None,
                    input: String::new(),
                    client,
                };
                s.users.insert(s.me, UserInfo { id: s.me, name: self.name.trim().into(), channel: 0 });
                for e in s.client.audio_errors.clone() {
                    s.system(0, format!("⚠ {e}"));
                }
                self.error = None;
                self.session = Some(s);
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(80.0);
            ui.heading("DuskHope");
            ui.add_space(16.0);
            ui.add(egui::TextEdit::singleline(&mut self.server).hint_text("server  (host:7878)").desired_width(260.0));
            ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("nickname").desired_width(260.0));
            ui.add_space(8.0);
            let ready = !self.server.trim().is_empty() && !self.name.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Connect")).clicked() {
                let ctx = ui.ctx().clone();
                self.connect(&ctx);
            }
            if let Some(e) = &self.error {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
        });
    }
}

fn pump(s: &mut Session) {
    let events: Vec<Event> = s.client.poll_events().collect();
    for ev in events {
        match ev {
            Event::UserJoined(u) => {
                let ch = u.channel;
                s.system(ch, format!("{} connected", u.name));
                s.users.insert(u.id, u);
            }
            Event::UserLeft(id) => {
                let ch = s.users.get(&id).map(|u| u.channel);
                let name = s.name(id);
                if let Some(ch) = ch {
                    s.system(ch, format!("{name} disconnected"));
                }
                s.users.remove(&id);
            }
            Event::UserMoved { user, channel } => {
                let name = s.name(user);
                if let Some(u) = s.users.get_mut(&user) {
                    u.channel = channel;
                }
                s.system(channel, format!("{name} joined the channel"));
            }
            Event::Chat { from, channel, text, ts_ms } => {
                let from = s.name(from);
                s.chat.entry(channel).or_default().push(ChatLine { from, text, ts_ms, system: false });
            }
            Event::FileShared(f) => {
                let msg = format!("{} shared “{}”", s.name(f.from), f.name);
                s.system(f.channel, msg);
                s.files.push(f);
            }
            Event::Rtt(d) => s.rtt_ms = Some(d.as_secs_f32() * 1000.0),
            Event::ServerError(e) => {
                let ch = s.my_channel();
                s.system(ch, format!("server: {e}"));
            }
            Event::Disconnected(r) => s.disconnected = Some(r),
            Event::Transfer(_) => {}
        }
    }
    // Transfer progress.
    for (rx, t) in s.transfers.iter_mut() {
        for upd in rx.try_iter() {
            if upd.finished {
                t.finished = true;
                t.error = upd.error;
                if t.error.is_none() {
                    t.done = t.total.max(t.done);
                }
            } else {
                *t = upd;
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let Some(s) = self.session.as_mut() else {
            egui::CentralPanel::default().show_inside(ui, |ui| self.login_ui(ui));
            return;
        };
        pump(s);
        if let Some(reason) = s.disconnected.take() {
            self.error = Some(format!("Disconnected: {reason}"));
            self.session = None;
            return;
        }

        // Push-to-talk: hold ` (backtick) while a text box is not focused.
        let ptt_key = ctx.input(|i| i.key_down(egui::Key::Backtick)) && !ctx.egui_wants_keyboard_input();
        s.client.set_ptt(ptt_key);
        // Keep meters/speaking indicators animating.
        ctx.request_repaint_after(std::time::Duration::from_millis(50));

        let mut leave = false;
        egui::Panel::top("top").show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                let voice = s.client.voice_connected();
                ui.label(if voice { RichText::new("● voice").color(Color32::LIGHT_GREEN) } else { RichText::new("● voice…").color(Color32::YELLOW) });
                let (txt, tip) = match &s.client.tls_trust {
                    TlsTrust::CaVerified => ("🔒 verified".to_string(), "Certificate verified by a public CA".to_string()),
                    TlsTrust::Pinned(fp) => ("🔒 pinned".to_string(), format!("Matches the certificate pinned on first use\nSHA-256 {fp}")),
                    TlsTrust::NewlyPinned(fp) => ("🔒 new server".to_string(), format!("Self-signed server pinned on first use. Compare with the fingerprint your server printed.\nSHA-256 {fp}")),
                    TlsTrust::Unknown => ("🔓 unknown".to_string(), String::new()),
                };
                ui.label(txt).on_hover_text(tip);
                if let Some(r) = s.rtt_ms {
                    ui.label(format!("{r:.0} ms"));
                }
                ui.separator();
                let mut mode = s.client.mode();
                egui::ComboBox::from_id_salt("mode")
                    .selected_text(match mode { MicMode::Open => "Open mic", MicMode::Vad => "Voice activity", MicMode::Ptt => "Push to talk (`)" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut mode, MicMode::Vad, "Voice activity");
                        ui.selectable_value(&mut mode, MicMode::Ptt, "Push to talk (`)");
                        ui.selectable_value(&mut mode, MicMode::Open, "Open mic");
                    });
                s.client.set_mode(mode);
                let mut muted = s.client.muted();
                if ui.toggle_value(&mut muted, "🎙 Mute").changed() {
                    s.client.set_muted(muted);
                }
                let mut deaf = s.client.deafened();
                if ui.toggle_value(&mut deaf, "🎧 Deafen").changed() {
                    s.client.set_deafened(deaf);
                }
                if mode == MicMode::Ptt {
                    let b = ui.button("Hold to talk");
                    if b.is_pointer_button_down_on() {
                        s.client.set_ptt(true);
                    }
                }
                ui.separator();
                let lvl = (s.client.input_level() * 6.0).min(1.0);
                ui.add(egui::ProgressBar::new(lvl).desired_width(120.0).fill(if s.client.transmitting() { Color32::LIGHT_GREEN } else { Color32::GRAY }));
                if mode == MicMode::Vad {
                    let mut th = s.client.vad_threshold();
                    if ui.add(egui::Slider::new(&mut th, 0.002..=0.1).logarithmic(true).text("sens")).changed() {
                        s.client.set_vad_threshold(th);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Disconnect").clicked() {
                        leave = true;
                    }
                });
            });
        });

        let speaking = s.client.speaking();
        let my_ch = s.my_channel();
        let mut join: Option<ChannelId> = None;
        egui::Panel::left("channels").default_size(210.0).show_inside(ui, |ui| {
            ui.heading("Channels");
            for ch in s.client.welcome.channels.clone() {
                let here = ch.id == my_ch;
                let label = RichText::new(format!("# {}", ch.name)).strong();
                let r = ui.selectable_label(here, label);
                if r.double_clicked() || (r.clicked() && !here) {
                    join = Some(ch.id);
                }
                let mut members: Vec<&UserInfo> = s.users.values().filter(|u| u.channel == ch.id).collect();
                members.sort_by_key(|u| u.id);
                for u in members {
                    let talking = if u.id == s.me { s.client.transmitting() } else { speaking.contains(&u.id) };
                    ui.horizontal(|ui| {
                        ui.add_space(16.0);
                        let dot = if talking { RichText::new("●").color(Color32::LIGHT_GREEN) } else { RichText::new("○").weak() };
                        ui.label(dot);
                        let mut t = RichText::new(&u.name);
                        if u.id == s.me {
                            t = t.italics();
                        }
                        ui.label(t);
                    });
                }
            }
        });
        if let Some(c) = join {
            s.client.join_channel(c);
        }

        let mut send: Option<String> = None;
        let mut attach = false;
        egui::Panel::bottom("input").show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("📎").on_hover_text("Share a file in this channel").clicked() {
                    attach = true;
                }
                let r = ui.add(egui::TextEdit::singleline(&mut s.input).hint_text("Message…").desired_width(ui.available_width() - 60.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Send").clicked() || enter) && !s.input.trim().is_empty() {
                    send = Some(std::mem::take(&mut s.input));
                    r.request_focus();
                }
            });
        });
        if let Some(t) = send {
            s.client.send_chat(t);
        }
        if attach {
            if let Some(path) = rfd::FileDialog::new().pick_file() {
                let c = ctx.clone();
                let rx = s.client.upload_file(path.clone(), move || c.request_repaint());
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                s.transfers.push((rx, Transfer { name, upload: true, done: 0, total: 0, finished: false, error: None }));
            }
        }

        let mut download: Option<FileInfo> = None;
        egui::CentralPanel::default().show_inside(ui, |ui| {
            // Transfers & files of this channel
            let files: Vec<FileInfo> = s.files.iter().filter(|f| f.channel == my_ch).cloned().collect();
            if !files.is_empty() || !s.transfers.is_empty() {
                egui::CollapsingHeader::new(format!("Files ({})", files.len())).default_open(true).show(ui, |ui| {
                    for f in &files {
                        ui.horizontal(|ui| {
                            ui.label(format!("📄 {}  ({})  — {}", f.name, human(f.size), s.name(f.from)));
                            if ui.small_button("Download").clicked() {
                                download = Some(f.clone());
                            }
                        });
                    }
                    for (_, t) in &s.transfers {
                        let frac = if t.total > 0 { t.done as f32 / t.total as f32 } else { 0.0 };
                        let label = match (&t.error, t.finished) {
                            (Some(e), _) => format!("{} failed: {e}", t.name),
                            (None, true) => format!("{} done", t.name),
                            _ => format!("{} {}", if t.upload { "↑" } else { "↓" }, t.name),
                        };
                        ui.add(egui::ProgressBar::new(if t.finished { 1.0 } else { frac }).text(label));
                    }
                });
                ui.separator();
            }
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                for l in s.chat.get(&my_ch).into_iter().flatten() {
                    if l.system {
                        ui.label(RichText::new(&l.text).weak().italics());
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(clock(l.ts_ms)).weak());
                            ui.label(RichText::new(&l.from).strong());
                            ui.label(&l.text);
                        });
                    }
                }
            });
        });
        if let Some(f) = download {
            if let Some(dest) = rfd::FileDialog::new().set_file_name(&f.name).save_file() {
                let c = ctx.clone();
                let name = f.name.clone();
                let total = f.size;
                let rx = s.client.download_file(f, dest, move || c.request_repaint());
                s.transfers.push((rx, Transfer { name, upload: false, done: 0, total, finished: false, error: None }));
            }
        }

        if leave {
            self.session = None;
        }
    }
}

fn human(b: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 1024.0 && i < 3 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn clock(ts_ms: u64) -> String {
    let s = ts_ms / 1000 % 86_400; // UTC; local time zones come with the settings work
    format!("{:02}:{:02}", s / 3600, s / 60 % 60)
}

fn main() -> eframe::Result {
    tracing_subscriber::fmt::init();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 620.0]).with_title("DuskHope"),
        ..Default::default()
    };
    eframe::run_native(
        "DuskHope",
        opts,
        Box::new(|_| Ok(Box::new(App { server: "127.0.0.1:7878".into(), ..Default::default() }))),
    )
}
