mod store;
mod theme;

use std::{
    collections::HashMap,
    sync::mpsc::{channel, Receiver as StdReceiver, Sender as StdSender},
    thread,
    time::Duration,
};

use crossbeam_channel::Receiver;
use duskhope_client_core::{
    ChannelId, ChannelNode, Client, Event, FileInfo, MicMode, ServerKind, TlsTrust, Transfer, UserId, UserInfo,
};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, RichText, Sense, Stroke};
use store::{Kind, KeyMsg, Profile};
use theme::{ACCENT, CARD, CARD_HOVER, DANGER, GREEN, MUTED, PANEL};

struct ChatLine {
    from: String,
    text: String,
    ts_ms: u64,
    system: bool,
}

struct Session {
    client: Client,
    me: UserId,
    title: String,
    channels: Vec<ChannelNode>,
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

#[derive(Default, Clone)]
struct Form {
    kind: Kind,
    name: String,
    address: String,
    nickname: String,
    password: String,
    save: bool,
}

type ConnectResult = Result<Client, String>;

struct App {
    profiles: Vec<Profile>,
    passwords: HashMap<String, String>,
    selected: Option<usize>,
    form: Form,
    error: Option<String>,
    notice: Option<String>,
    pending: Option<StdReceiver<ConnectResult>>,
    key_tx: StdSender<KeyMsg>,
    key_rx: StdReceiver<KeyMsg>,
    session: Option<Session>,
}

impl App {
    fn new() -> Self {
        let profiles = store::load();
        let (key_tx, key_rx) = channel();
        store::load_passwords(profiles.iter().map(Profile::id).collect(), key_tx.clone());
        let mut app = Self {
            profiles,
            passwords: HashMap::new(),
            selected: None,
            form: Form { address: "127.0.0.1:7878".into(), save: true, ..Default::default() },
            error: None,
            notice: None,
            pending: None,
            key_tx,
            key_rx,
            session: None,
        };
        if !app.profiles.is_empty() {
            app.select(0);
        }
        app
    }

    fn select(&mut self, i: usize) {
        let p = self.profiles[i].clone();
        self.form = Form {
            kind: p.kind,
            name: p.name.clone(),
            address: p.address.clone(),
            nickname: p.nickname.clone(),
            password: self.passwords.get(&p.id()).cloned().unwrap_or_default(),
            save: true,
        };
        self.selected = Some(i);
        self.error = None;
    }

    fn new_connection(&mut self) {
        self.form = Form { address: String::new(), save: true, ..Default::default() };
        self.selected = None;
        self.error = None;
    }

    fn start_connect(&mut self, ctx: &egui::Context) {
        let f = self.form.clone();
        let (tx, rx) = channel();
        let (c1, c2) = (ctx.clone(), ctx.clone());
        thread::spawn(move || {
            let wake = move || c1.request_repaint();
            let r = match f.kind {
                Kind::Dusk => Client::connect(f.address.trim(), f.nickname.trim(), &f.password, wake),
                Kind::TeamSpeak => Client::connect_teamspeak(f.address.trim(), f.nickname.trim(), &f.password, wake),
            }
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
            c2.request_repaint();
        });
        self.pending = Some(rx);
        self.error = None;
    }

    fn finish_connect(&mut self, client: Client) {
        let f = self.form.clone();
        let w = client.welcome.clone();
        if f.save {
            let p = Profile { kind: f.kind, name: f.name.trim().into(), address: f.address.trim().into(), nickname: f.nickname.trim().into() };
            let id = p.id();
            match self.profiles.iter().position(|q| q.id() == id) {
                Some(i) => self.profiles[i] = p,
                None => self.profiles.push(p),
            }
            self.selected = self.profiles.iter().position(|q| q.id() == id);
            store::save(&self.profiles);
            store::set_password(id.clone(), f.password.clone(), self.key_tx.clone());
            self.passwords.insert(id, f.password.clone());
        }
        let title = if f.name.trim().is_empty() { f.address.trim().to_string() } else { f.name.trim().to_string() };
        let mut s = Session {
            me: w.user,
            title,
            channels: w.channels,
            users: w.users.into_iter().map(|u| (u.id, u)).collect(),
            files: w.files,
            chat: HashMap::new(),
            transfers: Vec::new(),
            rtt_ms: None,
            input: String::new(),
            disconnected: None,
            client,
        };
        // DuskHope's welcome omits our own entry; TeamSpeak's snapshot already has the real one.
        let (me, nick) = (s.me, f.nickname.trim().to_string());
        s.users.entry(me).or_insert(UserInfo { id: me, name: nick, channel: 0 });
        self.session = Some(s);
    }

    fn drain_background(&mut self) {
        while let Ok(m) = self.key_rx.try_recv() {
            match m {
                KeyMsg::Loaded(id, pw) => {
                    self.passwords.insert(id.clone(), pw.clone());
                    if self.selected.is_some_and(|i| self.profiles[i].id() == id) && self.form.password.is_empty() {
                        self.form.password = pw;
                    }
                }
                KeyMsg::Failed(e) => self.notice = Some(e),
            }
        }
        if let Some(rx) = &self.pending {
            if let Ok(r) = rx.try_recv() {
                self.pending = None;
                match r {
                    Ok(c) => self.finish_connect(c),
                    Err(e) => self.error = Some(e),
                }
            }
        }
    }

    // ───────────────────────── login screen ─────────────────────────

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let busy = self.pending.is_some();
        let mut select = None;
        let mut delete = None;
        let mut add_new = false;

        egui::Panel::left("profiles").exact_size(290.0).resizable(false).show_inside(ui, |ui| {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("DuskHope").size(22.0).strong());
            });
            ui.add_space(4.0);
            ui.label(RichText::new("SAVED CONNECTIONS").size(11.0).color(MUTED));
            let list_h = ui.available_height() - 52.0;
            egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                if self.profiles.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Nothing saved yet.\nConnect once and it will show up here.").color(MUTED));
                }
                for (i, p) in self.profiles.iter().enumerate() {
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), Sense::click());
                    let sel = self.selected == Some(i);
                    let fill = if sel { ACCENT.gamma_multiply(0.28) } else if resp.hovered() { CARD_HOVER } else { CARD };
                    let pnt = ui.painter();
                    pnt.rect_filled(rect, CornerRadius::same(10), fill);
                    if sel {
                        pnt.rect_stroke(rect, CornerRadius::same(10), Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
                    }
                    let av = egui::Rect::from_min_size(rect.min + egui::vec2(10.0, 9.0), egui::vec2(40.0, 40.0));
                    theme::paint_avatar(ui, av, p.title(), false);
                    let x = av.right() + 10.0;
                    let pnt = ui.painter();
                    pnt.text(egui::pos2(x, rect.top() + 21.0), Align2::LEFT_CENTER, clip(p.title(), 22), FontId::proportional(15.0), theme::TEXT);
                    pnt.text(
                        egui::pos2(x, rect.top() + 40.0),
                        Align2::LEFT_CENTER,
                        clip(&format!("{}{} · {}", if p.kind == Kind::TeamSpeak { "TS · " } else { "" }, p.nickname, p.address), 30),
                        FontId::proportional(12.0),
                        MUTED,
                    );
                    // delete "x"
                    let xr = egui::Rect::from_center_size(egui::pos2(rect.right() - 16.0, rect.top() + 16.0), egui::vec2(20.0, 20.0));
                    let xresp = ui.interact(xr, ui.id().with(("del", i)), Sense::click());
                    if resp.hovered() || xresp.hovered() {
                        let c = if xresp.hovered() { DANGER } else { MUTED };
                        let m = xr.center();
                        let pnt = ui.painter();
                        pnt.line_segment([m + egui::vec2(-4.0, -4.0), m + egui::vec2(4.0, 4.0)], Stroke::new(1.6, c));
                        pnt.line_segment([m + egui::vec2(-4.0, 4.0), m + egui::vec2(4.0, -4.0)], Stroke::new(1.6, c));
                    }
                    if xresp.clicked() {
                        delete = Some(i);
                    } else if resp.clicked() {
                        select = Some(i);
                    }
                    if resp.double_clicked() && !xresp.hovered() {
                        select = Some(i);
                        ctx.data_mut(|d| d.insert_temp(egui::Id::new("connect_now"), true));
                    }
                    ui.add_space(-2.0);
                }
            });
            ui.add_space(4.0);
            if ui.add_sized([ui.available_width(), 36.0], egui::Button::new("+  New connection")).clicked() {
                add_new = true;
            }
        });

        if let Some(i) = delete {
            let p = self.profiles.remove(i);
            store::delete_password(p.id());
            self.passwords.remove(&p.id());
            store::save(&self.profiles);
            self.selected = None;
        }
        if add_new {
            self.new_connection();
        }
        if let Some(i) = select {
            self.select(i);
        }

        let mut connect = ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new("connect_now"))).unwrap_or(false);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BG)).show_inside(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.5 - 215.0).max(24.0));
                ui.allocate_ui(egui::vec2(380.0, 430.0), |ui| {
                    egui::Frame::new().fill(PANEL).corner_radius(CornerRadius::same(14)).inner_margin(26.0).show(ui, |ui| {
                        ui.set_width(328.0);
                        let heading = match self.selected {
                            Some(i) => self.profiles[i].title().to_string(),
                            None => "New connection".to_string(),
                        };
                        ui.label(RichText::new(heading).size(20.0).strong());
                        ui.add_space(2.0);
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.horizontal(|ui| {
                                for k in [Kind::Dusk, Kind::TeamSpeak] {
                                    if ui.selectable_label(self.form.kind == k, k.label()).clicked() {
                                        self.form.kind = k;
                                    }
                                }
                            });
                            let ts = self.form.kind == Kind::TeamSpeak;
                            let mut enter = false;
                            enter |= field(ui, "Connection name", "optional", &mut self.form.name, false);
                            enter |= field(ui, "Server address", if ts { "host[:9987]" } else { "host:7878" }, &mut self.form.address, false);
                            enter |= field(ui, "Nickname", "how others see you", &mut self.form.nickname, false);
                            enter |= field(ui, "Server password", "if the server needs one", &mut self.form.password, true);
                            ui.checkbox(&mut self.form.save, "Save this connection");
                            ui.add_space(4.0);
                            let ready = !self.form.address.trim().is_empty() && !self.form.nickname.trim().is_empty();
                            let btn = egui::Button::new(RichText::new("Connect").size(16.0).strong().color(Color32::WHITE)).fill(ACCENT);
                            if ui.add_enabled(ready, btn.min_size(egui::vec2(ui.available_width(), 40.0))).clicked() || (enter && ready) {
                                connect = true;
                            }
                        });
                        if busy {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Connecting…").color(MUTED));
                            });
                        }
                        if let Some(e) = &self.error {
                            ui.colored_label(DANGER, e);
                        }
                        if let Some(n) = &self.notice {
                            ui.label(RichText::new(n).size(12.0).color(MUTED));
                        }
                    });
                });
            });
        });
        if connect && !busy {
            self.start_connect(&ctx);
        }
    }

    // ───────────────────────── session screen ─────────────────────────

    fn session_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(s) = self.session.as_mut() else { return };
        pump(s);
        if let Some(reason) = s.disconnected.take() {
            self.error = Some(format!("Disconnected: {reason}"));
            self.session = None;
            return;
        }

        // Push-to-talk: hold ` (backtick) while no text box has focus.
        let ptt_key = ctx.input(|i| i.key_down(egui::Key::Backtick)) && !ctx.egui_wants_keyboard_input();
        s.client.set_ptt(ptt_key);

        let speaking = s.client.speaking();
        let transmitting = s.client.transmitting();
        // Repaint fast only while something animates; idle sits at ~5 fps.
        let busy = transmitting || !speaking.is_empty() || ptt_key;
        ctx.request_repaint_after(Duration::from_millis(if busy { 40 } else { 200 }));

        let my_ch = s.my_channel();
        let mut leave = false;
        let mut join: Option<ChannelId> = None;

        egui::Panel::left("side").exact_size(250.0).resizable(false).show_inside(ui, |ui| {
            ui.add_space(10.0);
            ui.label(RichText::new(clip(&s.title, 24)).size(17.0).strong());
            ui.horizontal(|ui| {
                let (txt, tip) = match &s.client.tls_trust {
                    TlsTrust::CaVerified => ("secure · verified", "Certificate verified by a public CA".to_string()),
                    TlsTrust::Pinned(fp) => ("secure · pinned", format!("Matches the certificate pinned on first use\nSHA-256 {fp}")),
                    TlsTrust::NewlyPinned(fp) => ("secure · new server", format!("Self-signed certificate pinned on first use. Compare with the fingerprint your server printed.\nSHA-256 {fp}")),
                    TlsTrust::Unknown if s.client.kind == ServerKind::TeamSpeak => ("TeamSpeak · encrypted", "Connected with the TeamSpeak 3 protocol".to_string()),
                    TlsTrust::Unknown => ("not verified", String::new()),
                };
                ui.label(RichText::new(txt).size(12.0).color(GREEN)).on_hover_text(tip);
                if let Some(r) = s.rtt_ms {
                    ui.label(RichText::new(format!("{r:.0} ms")).size(12.0).color(MUTED));
                }
                if !s.client.voice_connected() {
                    ui.label(RichText::new("voice…").size(12.0).color(Color32::YELLOW));
                }
            });
            ui.add_space(4.0);

            let list_h = ui.available_height() - 150.0;
            egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                for ch in s.channels.iter() {
                    let here = ch.id == my_ch;
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), Sense::click());
                    let fill = if here { ACCENT.gamma_multiply(0.30) } else if resp.hovered() { CARD_HOVER } else { Color32::TRANSPARENT };
                    ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
                    ui.painter().text(rect.left_center() + egui::vec2(12.0 + ch.depth as f32 * 14.0, 0.0), Align2::LEFT_CENTER, format!("#  {}", clip(&ch.name, 26)), FontId::proportional(15.0), if here { theme::TEXT } else { MUTED });
                    if resp.clicked() && !here {
                        join = Some(ch.id);
                    }
                    let mut members: Vec<&UserInfo> = s.users.values().filter(|u| u.channel == ch.id).collect();
                    members.sort_by_key(|u| u.id);
                    for u in members {
                        let talking = if u.id == s.me { transmitting } else { speaking.contains(&u.id) };
                        ui.horizontal(|ui| {
                            ui.add_space(18.0 + ch.depth as f32 * 14.0);
                            theme::avatar(ui, &u.name, 24.0, talking);
                            let mut t = RichText::new(&u.name).size(14.0);
                            if u.id == s.me {
                                t = t.strong();
                            }
                            ui.label(t);
                        });
                    }
                    ui.add_space(2.0);
                }
            });

            // Your voice controls, pinned to the bottom of the sidebar.
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                egui::Frame::new().fill(theme::BG).corner_radius(CornerRadius::same(10)).inner_margin(10.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let mut mode = s.client.mode();
                    ui.horizontal(|ui| {
                        let mut muted = s.client.muted();
                        let mut deaf = s.client.deafened();
                        if toggle(ui, "Mute", &mut muted, DANGER) {
                            s.client.set_muted(muted);
                        }
                        if toggle(ui, "Deafen", &mut deaf, DANGER) {
                            s.client.set_deafened(deaf);
                        }
                        if ui.button("Leave").clicked() {
                            leave = true;
                        }
                    });
                    egui::ComboBox::from_id_salt("mode")
                        .width(ui.available_width())
                        .selected_text(match mode { MicMode::Open => "Open mic", MicMode::Vad => "Voice activity", MicMode::Ptt => "Push to talk  ( ` )" })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut mode, MicMode::Vad, "Voice activity");
                            ui.selectable_value(&mut mode, MicMode::Ptt, "Push to talk  ( ` )");
                            ui.selectable_value(&mut mode, MicMode::Open, "Open mic");
                        });
                    s.client.set_mode(mode);
                    let lvl = (s.client.input_level() * 6.0).min(1.0);
                    ui.add(egui::ProgressBar::new(lvl).desired_height(8.0).fill(if transmitting { GREEN } else { MUTED }));
                    if mode == MicMode::Vad {
                        let mut th = s.client.vad_threshold();
                        if ui.add(egui::Slider::new(&mut th, 0.002..=0.1).logarithmic(true).show_value(false).text("sensitivity")).changed() {
                            s.client.set_vad_threshold(th);
                        }
                    }
                    if mode == MicMode::Ptt {
                        let b = ui.add_sized([ui.available_width(), 30.0], egui::Button::new("Hold to talk"));
                        if b.is_pointer_button_down_on() {
                            s.client.set_ptt(true);
                        }
                    }
                    for e in s.client.audio_errors() {
                        ui.label(RichText::new(e).size(12.0).color(DANGER));
                    }
                });
            });
        });
        if let Some(c) = join {
            s.client.join_channel(c);
        }

        let mut send: Option<String> = None;
        let mut attach = false;
        egui::Panel::bottom("input").frame(egui::Frame::new().fill(theme::BG).inner_margin(12.0)).show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                if s.client.supports_files() && ui.button("Attach").on_hover_text("Share a file in this channel").clicked() {
                    attach = true;
                }
                let r = ui.add(egui::TextEdit::singleline(&mut s.input).hint_text("Message…").desired_width(ui.available_width() - 76.0).margin(egui::vec2(10.0, 8.0)));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.add(egui::Button::new("Send").fill(ACCENT)).clicked() || enter) && !s.input.trim().is_empty() {
                    send = Some(std::mem::take(&mut s.input));
                    r.request_focus();
                }
            });
        });
        if let Some(t) = send {
            s.client.send_chat(t);
        }
        if attach {
            if let Some(path) = pick_file() {
                let c = ctx.clone();
                let rx = s.client.upload_file(path.clone(), move || c.request_repaint());
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                s.transfers.push((rx, Transfer { name, upload: true, done: 0, total: 0, finished: false, error: None }));
            }
        }

        let mut download: Option<FileInfo> = None;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BG).inner_margin(16.0)).show_inside(ui, |ui| {
            let ch_name = s.channels.iter().find(|c| c.id == my_ch).map_or("", |c| c.name.as_str()).to_string();
            ui.label(RichText::new(format!("#  {ch_name}")).size(18.0).strong());
            ui.add_space(2.0);

            let files: Vec<FileInfo> = s.files.iter().filter(|f| f.channel == my_ch).cloned().collect();
            if !files.is_empty() || !s.transfers.is_empty() {
                egui::Frame::new().fill(PANEL).corner_radius(CornerRadius::same(10)).inner_margin(10.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("FILES ({})", files.len())).size(11.0).color(MUTED));
                    for f in &files {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&f.name).strong());
                            ui.label(RichText::new(format!("{}  ·  {}", human(f.size), s.name(f.from))).size(12.0).color(MUTED));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Download").clicked() {
                                    download = Some(f.clone());
                                }
                            });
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
                ui.add_space(6.0);
            }
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                for l in s.chat.get(&my_ch).into_iter().flatten() {
                    if l.system {
                        ui.label(RichText::new(&l.text).size(12.5).color(MUTED).italics());
                    } else {
                        ui.horizontal_top(|ui| {
                            theme::avatar(ui, &l.from, 30.0, false);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(&l.from).strong().color(theme::color_for(&l.from)));
                                    ui.label(RichText::new(clock(l.ts_ms)).size(11.5).color(MUTED));
                                });
                                ui.label(&l.text);
                            });
                        });
                    }
                }
            });
        });
        if let Some(f) = download {
            if let Some(dest) = save_file(&f.name) {
                let c = ctx.clone();
                let (name, total) = (f.name.clone(), f.size);
                let rx = s.client.download_file(f, dest, move || c.request_repaint());
                s.transfers.push((rx, Transfer { name, upload: false, done: 0, total, finished: false, error: None }));
            }
        }
        if leave {
            self.session = None;
        }
    }
}

fn field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String, password: bool) -> bool {
    ui.label(RichText::new(label).size(12.0).color(MUTED));
    let r = ui.add(egui::TextEdit::singleline(value).hint_text(hint).password(password).desired_width(f32::INFINITY).margin(egui::vec2(10.0, 8.0)));
    r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

/// A toggle button that turns `on_color` while active. Returns true when clicked.
fn toggle(ui: &mut egui::Ui, text: &str, on: &mut bool, on_color: Color32) -> bool {
    let b = egui::Button::new(RichText::new(text).color(if *on { Color32::WHITE } else { theme::TEXT })).fill(if *on { on_color } else { CARD });
    if ui.add(b).clicked() {
        *on = !*on;
        true
    } else {
        false
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

fn pump(s: &mut Session) {
    let events: Vec<Event> = s.client.poll_events().collect();
    for ev in events {
        match ev {
            Event::Snapshot { channels, users } => {
                let new: HashMap<UserId, UserInfo> = users.into_iter().map(|u| (u.id, u)).collect();
                let mut notes = Vec::new();
                for (id, u) in &new {
                    match s.users.get(id) {
                        None if *id != s.me => notes.push((u.channel, format!("{} connected", u.name))),
                        Some(old) if old.channel != u.channel && *id != s.me => {
                            notes.push((u.channel, format!("{} joined the channel", u.name)))
                        }
                        _ => {}
                    }
                }
                for (id, u) in &s.users {
                    if !new.contains_key(id) {
                        notes.push((u.channel, format!("{} disconnected", u.name)));
                    }
                }
                s.users = new;
                s.channels = channels;
                for (ch, text) in notes {
                    s.system(ch, text);
                }
            }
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
        self.drain_background();
        if self.session.is_some() {
            self.session_ui(ui);
        } else {
            self.login_ui(ui);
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

/// Start the UI. Desktop `main` and Android `android_main` both come through here.
pub fn run(mut opts: eframe::NativeOptions) -> eframe::Result {
    tracing_subscriber::fmt::init();
    if opts.viewport.inner_size.is_none() {
        opts.viewport = egui::ViewportBuilder::default().with_inner_size([1040.0, 660.0]).with_min_inner_size([760.0, 480.0]).with_title("DuskHope");
    }
    eframe::run_native(
        "DuskHope",
        opts,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(App::new()))
        }),
    )
}

pub fn desktop_options() -> eframe::NativeOptions {
    eframe::NativeOptions::default()
}

#[cfg(target_os = "android")]
mod android;

/// File pickers do not exist on Android yet (no `rfd` backend there).
#[cfg(not(target_os = "android"))]
fn pick_file() -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().pick_file()
}
#[cfg(target_os = "android")]
fn pick_file() -> Option<std::path::PathBuf> {
    None
}
#[cfg(not(target_os = "android"))]
fn save_file(name: &str) -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().set_file_name(name).save_file()
}
#[cfg(target_os = "android")]
fn save_file(_name: &str) -> Option<std::path::PathBuf> {
    None
}
