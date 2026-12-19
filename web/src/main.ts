import "./style.css";
import { audioSupported, MicMode, Voice } from "./audio";
import { Session, toUrl, webTransportSupported } from "./net";
import { ChannelInfo, ServerMsg, UserInfo } from "./protocol";

// ---------- tiny DOM helper ----------
type Child = Node | string | null | undefined | false;
function h<K extends keyof HTMLElementTagNameMap>(tag: K, props: Record<string, unknown> = {}, ...kids: Child[]): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") el.className = String(v);
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v as EventListener);
    else if (k in el) (el as unknown as Record<string, unknown>)[k] = v;
    else el.setAttribute(k, String(v));
  }
  for (const c of kids) if (c) el.append(c);
  return el;
}

const COLORS = ["#7c5cff", "#e0568a", "#2fa8c9", "#d9892b", "#3ea66b", "#b05fd6", "#c9602f", "#4f7bd9"];
function colorFor(name: string): string {
  let x = 0;
  for (const c of name) x = (x * 31 + c.charCodeAt(0)) >>> 0;
  return COLORS[x % COLORS.length]!;
}
function avatar(name: string, small = false): HTMLElement {
  return h("div", { class: "av" + (small ? " sm" : ""), style: `background:${colorFor(name)}` }, (name[0] ?? "?").toUpperCase());
}

// ---------- saved connections (passwords are deliberately never stored) ----------
interface Saved { title: string; address: string; nickname: string }
const KEY = "duskhope.connections";
const loadSaved = (): Saved[] => { try { return JSON.parse(localStorage.getItem(KEY) ?? "[]") as Saved[]; } catch { return []; } };
const storeSaved = (l: Saved[]) => localStorage.setItem(KEY, JSON.stringify(l));

const app = document.getElementById("app")!;

// ---------- login screen ----------
function loginView(prefill?: Saved, error = ""): void {
  app.replaceChildren();
  if (!webTransportSupported() || !audioSupported()) {
    app.append(h("div", { class: "formwrap" }, h("div", { class: "form" },
      h("h1", {}, "DuskHope"),
      h("p", {}, "This browser can't run the web client. It needs WebTransport and WebCodecs audio (current Chrome, Edge or Firefox; Safari support is limited). Use the desktop or Android app instead."))));
    return;
  }
  const saved = loadSaved();
  const title = h("input", { placeholder: "Home server", value: prefill?.title ?? "" });
  const addr = h("input", { placeholder: "voice.example.com or host:7879", value: prefill?.address ?? "", autocapitalize: "off", spellcheck: false });
  const nick = h("input", { placeholder: "Your nickname", value: prefill?.nickname ?? "", maxLength: 32 });
  const pass = h("input", { type: "password", placeholder: "Server password (if any)", autocomplete: "current-password" });
  const save = h("input", { type: "checkbox", checked: true, style: "width:auto" });
  const err = h("div", { class: "err" }, error);
  const go = h("button", { class: "primary", type: "submit" }, "Connect");

  const form = h("form", { class: "form", onsubmit: (e: Event) => {
    e.preventDefault();
    if (!addr.value.trim() || !nick.value.trim()) { err.textContent = "Enter a server address and a nickname."; return; }
    go.disabled = true; go.textContent = "Connecting…"; err.textContent = "";
    if (save.checked) {
      const s: Saved = { title: title.value.trim() || addr.value.trim(), address: addr.value.trim(), nickname: nick.value.trim() };
      storeSaved([s, ...loadSaved().filter((x) => x.address !== s.address || x.nickname !== s.nickname)]);
    }
    void connect(addr.value, nick.value.trim(), pass.value, () => loginView({ title: title.value, address: addr.value, nickname: nick.value }, lastError));
  } },
    h("h1", {}, "DuskHope"),
    h("div", { class: "note" }, "Low-latency voice chat"),
    h("label", {}, "Connection name"), title,
    h("label", {}, "Server address"), addr,
    h("label", {}, "Nickname"), nick,
    h("label", {}, "Password"), pass,
    h("label", {}, h("span", {}, save, " Save this connection (the password is never saved)")),
    h("div", { style: "margin-top:14px" }, go), err);

  const list = saved.map((s) => h("div", { class: "conn", onclick: () => loginView(s) },
    avatar(s.title), h("div", {}, h("div", {}, s.title), h("div", { class: "sys" }, `${s.nickname} · ${s.address}`)),
    h("button", { class: "x", title: "Forget", onclick: (e: Event) => { e.stopPropagation(); storeSaved(loadSaved().filter((x) => x !== s && !(x.address === s.address && x.nickname === s.nickname))); loginView(prefill); } }, "✕")));
  app.append(h("div", { class: "login" },
    h("div", { class: "side" }, h("h3", {}, "Saved connections"), ...(list.length ? list : [h("div", { class: "sys" }, "Nothing saved yet.")])),
    h("div", { class: "formwrap" }, form)));
}

let lastError = "";

// ---------- session screen ----------
async function connect(address: string, nickname: string, password: string, back: () => void): Promise<void> {
  let session: Session | undefined;
  let voice: Voice | undefined;
  try {
    const users = new Map<number, UserInfo>();
    let channels: ChannelInfo[] = [];
    let me = 0;
    let seq = 0;
    const ui = sessionView(nickname);

    voice = new Voice((opus) => session?.sendVoice(seq++ >>> 0, opus));
    const v = voice;
    (window as unknown as { __dh: unknown }).__dh = v.stats;
    session = await Session.connect(toUrl(address), nickname, password, {
      onMsg: (m: ServerMsg) => handle(m),
      onVoice: (sender, s, opus) => v.receive(sender, s, opus),
      onClose: (why) => { v.stop(); lastError = why === "connection closed" ? "Disconnected from the server." : `Disconnected: ${why}`; clearInterval(tick); back(); },
    });
    me = session.welcome.user;
    channels = session.welcome.channels;
    for (const u of session.welcome.users) users.set(u.id, u);
    await voice.start();
    const sess = session;

    const render = () => ui.render(channels, [...users.values()], me, voice!, (id) => sess.send({ Join: { channel: id } }));
    function handle(m: ServerMsg) {
      if ("UserJoined" in m) { users.set(m.UserJoined.id, m.UserJoined); ui.sys(`${m.UserJoined.name} joined`); }
      else if ("UserLeft" in m) { const u = users.get(m.UserLeft); users.delete(m.UserLeft); voice?.forget(m.UserLeft); if (u) ui.sys(`${u.name} left`); }
      else if ("UserMoved" in m) { const u = users.get(m.UserMoved.user); if (u) u.channel = m.UserMoved.channel; }
      else if ("Chat" in m) { ui.chat(users.get(m.Chat.from)?.name ?? "?", m.Chat.text, m.Chat.ts_ms); }
      render();
    }
    users.set(me, users.get(me) ?? { id: me, name: nickname, channel: 0 });
    ui.onSend = (t) => sess.send({ Chat: { text: t } });
    ui.onLeave = () => { sess.close(); };
    render();
    const tick = setInterval(() => ui.tick(voice!, users, me), 100);
    ui.bindKeys(voice);
  } catch (e) {
    voice?.stop();
    session?.close();
    lastError = String((e as Error)?.message ?? e);
    back();
  }
}

function sessionView(nick: string) {
  app.replaceChildren();
  const list = h("div", { class: "list" });
  const log = h("div", { class: "log" });
  const input = h("input", { placeholder: "Message the channel…", maxLength: 4000 });
  const title = h("div", {}, h("b", {}, "Lobby"));
  const meter = h("div", { class: "meter" }, h("i"));
  const meterBar = meter.firstElementChild as HTMLElement;
  const mute = h("button", {}, "🎤 Mute");
  const deaf = h("button", {}, "🔇 Deafen");
  const mode = h("select", {}, h("option", { value: "vad" }, "Voice activity"), h("option", { value: "ptt" }, "Push to talk"), h("option", { value: "open" }, "Open mic"));
  const sens = h("input", { type: "range", min: "0", max: "100", value: "30" });
  const pttBtn = h("button", {}, "Hold to talk (or Space)");
  const api = {
    onSend: (_t: string) => {}, onLeave: () => {},
    render(channels: ChannelInfo[], users: UserInfo[], me: number, voice: Voice, join: (id: number) => void) {
      list.replaceChildren();
      const mine = users.find((u) => u.id === me)?.channel;
      for (const c of channels) {
        list.append(h("div", { class: "chan" + (c.id === mine ? " cur" : ""), onclick: () => join(c.id) }, "# ", c.name));
        for (const u of users.filter((x) => x.channel === c.id)) {
          list.append(h("div", { class: "user" + (u.id === me ? " me" : ""), "data-uid": String(u.id) }, avatar(u.name, true), u.name));
        }
      }
      title.replaceChildren(h("b", {}, channels.find((c) => c.id === mine)?.name ?? "Lobby"));
      void voice;
    },
    sys(t: string) { log.append(h("div", { class: "sys" }, t)); log.scrollTop = log.scrollHeight; },
    chat(from: string, text: string, ts: number) {
      const d = new Date(ts);
      const t = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
      log.append(h("div", { class: "msg" }, avatar(from), h("div", { class: "b" },
        h("div", {}, h("span", { class: "n", style: `color:${colorFor(from)}` }, from), h("span", { class: "t" }, t)),
        h("div", { class: "txt" }, text))));
      log.scrollTop = log.scrollHeight;
    },
    tick(voice: Voice, users: Map<number, UserInfo>, me: number) {
      meterBar.style.width = `${Math.min(100, voice.level * 600)}%`;
      meter.classList.toggle("tx", voice.transmitting);
      for (const el of list.querySelectorAll<HTMLElement>(".user")) {
        const id = Number(el.dataset.uid);
        el.classList.toggle("speaking", id === me ? voice.transmitting : voice.isSpeaking(id));
      }
      void users;
    },
    bindKeys(voice: Voice) {
      mute.onclick = () => { voice.muted = !voice.muted; mute.classList.toggle("on", voice.muted); mute.textContent = voice.muted ? "🎤 Muted" : "🎤 Mute"; };
      deaf.onclick = () => { voice.setDeafened(!voice.deafened); deaf.classList.toggle("on", voice.deafened); deaf.textContent = voice.deafened ? "🔇 Deafened" : "🔇 Deafen"; };
      mode.onchange = () => { voice.mode = mode.value as MicMode; };
      sens.oninput = () => { voice.vadThreshold = (Number(sens.value) / 100) * 0.08 + 0.002; };
      sens.oninput(new Event("input"));
      const down = () => { voice.ptt = true; }, up = () => { voice.ptt = false; };
      pttBtn.onpointerdown = down; pttBtn.onpointerup = up; pttBtn.onpointerleave = up;
      addEventListener("keydown", (e) => { if (e.code === "Space" && document.activeElement !== input && !e.repeat) { voice.ptt = true; e.preventDefault(); } });
      addEventListener("keyup", (e) => { if (e.code === "Space") voice.ptt = false; });
    },
  };
  app.append(h("div", { class: "main" },
    h("div", { class: "chans" }, list,
      h("div", { class: "controls" },
        h("div", { class: "row" }, mute, deaf), mode, pttBtn,
        h("label", { style: "margin:0" }, "Mic sensitivity"), sens, meter,
        h("button", { onclick: () => api.onLeave() }, "Disconnect"))),
    h("div", { class: "chat" },
      h("div", { class: "top" }, title, h("span", { class: "sys" }, nick)),
      log,
      h("form", { class: "send", onsubmit: (e: Event) => { e.preventDefault(); const t = input.value.trim(); if (t) { api.onSend(t); input.value = ""; } } },
        input, h("button", { class: "primary", type: "submit" }, "Send")))));
  return api;
}

loginView();
if ("serviceWorker" in navigator && location.protocol === "https:") {
  navigator.serviceWorker.register("sw.js").catch(() => {});
}
