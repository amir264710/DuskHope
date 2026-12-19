import { describe, expect, it } from "vitest";
import { encodeFrame, FrameParser, packVoice, unpackVoice } from "../src/protocol";

const frame = (obj: unknown) => {
  const body = new TextEncoder().encode(JSON.stringify(obj));
  const out = new Uint8Array(4 + body.length);
  new DataView(out.buffer).setUint32(0, body.length, true);
  out.set(body, 4);
  return out;
};

describe("control frames", () => {
  // These byte strings are asserted verbatim by the Rust test `json_codec_roundtrip_and_shape`.
  it("matches the server's JSON shapes", () => {
    const b = encodeFrame({ Join: { channel: 3 } });
    expect(new TextDecoder().decode(b.subarray(4))).toBe('{"Join":{"channel":3}}');
    const h = encodeFrame({ Control: { name: "a", password: "" } });
    expect(new TextDecoder().decode(h.subarray(4))).toBe('{"Control":{"name":"a","password":""}}');
  });

  it("parses frames split across arbitrary chunks", () => {
    const a = frame({ Pong: 7 });
    const b = frame({ UserLeft: 2 });
    const all = new Uint8Array([...a, ...b]);
    const p = new FrameParser();
    const got: unknown[] = [];
    for (let i = 0; i < all.length; i += 3) got.push(...p.push(all.subarray(i, i + 3)));
    expect(got).toEqual([{ Pong: 7 }, { UserLeft: 2 }]);
  });

  it("rejects oversize frames", () => {
    const bad = new Uint8Array(4);
    new DataView(bad.buffer).setUint32(0, 2 << 20, true);
    expect(() => new FrameParser().push(bad)).toThrow();
  });
});

describe("voice datagrams", () => {
  it("packs page->server", () => {
    const p = packVoice(0x01020304, new Uint8Array([9, 8]));
    expect([...p]).toEqual([4, 3, 2, 1, 9, 8]);
  });
  it("unpacks server->page", () => {
    const d = new Uint8Array([5, 0, 0, 0, 6, 0, 0, 0, 1, 2, 3]);
    expect(unpackVoice(d)).toMatchObject({ sender: 5, seq: 6 });
    expect([...unpackVoice(d)!.opus]).toEqual([1, 2, 3]);
    expect(unpackVoice(new Uint8Array(8))).toBeNull();
  });
});
