import {
  ChannelInfo, ClientMsg, encodeFrame, FrameParser, packVoice, ServerMsg, unpackVoice, UserInfo,
} from "./protocol";

export interface Welcome { user: number; channels: ChannelInfo[]; users: UserInfo[] }

export interface Handlers {
  onMsg(m: ServerMsg): void;
  onVoice(sender: number, seq: number, opus: Uint8Array): void;
  onClose(reason: string): void;
}

export function webTransportSupported(): boolean {
  return typeof WebTransport !== "undefined";
}

/** One logged-in session: a JSON control stream plus datagram voice over WebTransport. */
export class Session {
  private constructor(
    private wt: WebTransport,
    private ctrl: WritableStreamDefaultWriter<Uint8Array>,
    private dg: WritableStreamDefaultWriter<Uint8Array>,
    readonly welcome: Welcome,
  ) {}

  static async connect(url: string, name: string, password: string, h: Handlers): Promise<Session> {
    const wt = new WebTransport(url);
    await wt.ready;
    const bi = await wt.createBidirectionalStream();
    const ctrl = bi.writable.getWriter();
    await ctrl.write(encodeFrame({ Control: { name, password } }));

    const reader = bi.readable.getReader();
    const parser = new FrameParser();
    let pending: ServerMsg[] = [];
    while (pending.length === 0) {
      const { value, done } = await reader.read();
      if (done) throw new Error("server closed the connection");
      pending = parser.push(value);
    }
    const first = pending.shift()!;
    if ("Error" in first) {
      wt.close();
      throw new Error(first.Error);
    }
    if (!("Welcome" in first)) throw new Error("unexpected reply from server");
    const w = first.Welcome;
    const s = new Session(wt, ctrl, wt.datagrams.writable.getWriter(), {
      user: w.user, channels: w.channels, users: w.users,
    });

    let closed = false;
    const finish = (why: string) => {
      if (!closed) {
        closed = true;
        h.onClose(why);
      }
    };
    wt.closed.then(() => finish("connection closed"), (e: unknown) => finish(String((e as Error)?.message ?? e)));

    void (async () => {
      try {
        for (const m of pending) h.onMsg(m);
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          for (const m of parser.push(value)) {
            if ("Error" in m) finish(m.Error);
            else h.onMsg(m);
          }
        }
      } catch (e) {
        finish(String((e as Error)?.message ?? e));
      }
      finish("connection closed");
    })();

    void (async () => {
      const r = wt.datagrams.readable.getReader();
      try {
        for (;;) {
          const { value, done } = await r.read();
          if (done) break;
          const v = unpackVoice(value);
          if (v) h.onVoice(v.sender, v.seq, v.opus);
        }
      } catch {
        /* closed */
      }
    })();
    return s;
  }

  send(msg: ClientMsg): void {
    void this.ctrl.write(encodeFrame(msg)).catch(() => {});
  }

  /** Fire and forget: voice is realtime, a dropped frame is better than a late one. */
  sendVoice(seq: number, opus: Uint8Array): void {
    void this.dg.write(packVoice(seq, opus)).catch(() => {});
  }

  close(): void {
    this.wt.close();
  }
}

/** "host", "host:port" or a full https URL -> WebTransport URL. */
export function toUrl(address: string): string {
  const a = address.trim();
  if (/^https:\/\//i.test(a)) return a;
  const withPort = /:\d+$/.test(a) || a.startsWith("[") ? a : `${a}:7879`;
  return `https://${withPort}/`;
}
