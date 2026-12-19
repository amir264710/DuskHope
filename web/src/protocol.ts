// Wire types shared with the Rust server (`duskhope-protocol`). Control frames are
// `[u32 le length][JSON]` using serde's externally tagged enums.

export interface ChannelInfo { id: number; name: string }
export interface UserInfo { id: number; name: string; channel: number }
export interface FileInfo { id: number; name: string; size: number; from: number; channel: number }

export type ServerMsg =
  | { Welcome: { user: number; voice_key: number[]; file_token: number[]; channels: ChannelInfo[]; users: UserInfo[]; files: FileInfo[] } }
  | { UserJoined: UserInfo }
  | { UserLeft: number }
  | { UserMoved: { user: number; channel: number } }
  | { Chat: { from: number; channel: number; text: string; ts_ms: number } }
  | { FileShared: FileInfo }
  | { Pong: number }
  | { Error: string };

export type ClientMsg = { Join: { channel: number } } | { Chat: { text: string } } | { Ping: number };
export type Hello = { Control: { name: string; password: string } };

export const MAX_FRAME = 1 << 20;
export const FRAME_SAMPLES = 960; // 20 ms at 48 kHz

const enc = new TextEncoder();
const dec = new TextDecoder();

export function encodeFrame(msg: ClientMsg | Hello): Uint8Array {
  const body = enc.encode(JSON.stringify(msg));
  if (body.length > MAX_FRAME) throw new Error("frame too large");
  const out = new Uint8Array(4 + body.length);
  new DataView(out.buffer).setUint32(0, body.length, true);
  out.set(body, 4);
  return out;
}

/** Incremental frame parser: feed arbitrary chunks, get whole messages out. */
export class FrameParser {
  private buf: Uint8Array = new Uint8Array(0);

  push(chunk: Uint8Array): ServerMsg[] {
    if (this.buf.length === 0) this.buf = chunk;
    else {
      const m = new Uint8Array(this.buf.length + chunk.length);
      m.set(this.buf);
      m.set(chunk, this.buf.length);
      this.buf = m;
    }
    const out: ServerMsg[] = [];
    for (;;) {
      if (this.buf.length < 4) break;
      const len = new DataView(this.buf.buffer, this.buf.byteOffset).getUint32(0, true);
      if (len > MAX_FRAME) throw new Error("frame too large");
      if (this.buf.length < 4 + len) break;
      out.push(JSON.parse(dec.decode(this.buf.subarray(4, 4 + len))) as ServerMsg);
      this.buf = this.buf.subarray(4 + len);
    }
    return out;
  }
}

// ---- voice datagrams (QUIC already encrypts them) ----
// page -> server: [frame_seq u32 le][opus]      server -> page: [sender u32 le][frame_seq u32 le][opus]

export function packVoice(seq: number, opus: Uint8Array): Uint8Array {
  const out = new Uint8Array(4 + opus.length);
  new DataView(out.buffer).setUint32(0, seq >>> 0, true);
  out.set(opus, 4);
  return out;
}

export function unpackVoice(p: Uint8Array): { sender: number; seq: number; opus: Uint8Array } | null {
  if (p.length <= 8) return null;
  const v = new DataView(p.buffer, p.byteOffset, p.byteLength);
  return { sender: v.getUint32(0, true), seq: v.getUint32(4, true), opus: p.subarray(8) };
}
