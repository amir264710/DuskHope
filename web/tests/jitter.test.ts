import { describe, expect, it } from "vitest";
import { Mixer, PREBUFFER_FRAMES, SeqFilter, MAX_QUEUE_FRAMES } from "../src/jitter";

const frame = (v: number, n = 960) => new Float32Array(n).fill(v);

describe("Mixer", () => {
  it("stays silent until the prebuffer is filled", () => {
    const m = new Mixer();
    const out = new Float32Array(128);
    m.push(1, frame(0.5));
    expect(m.pull(out)).toBe(0);
    expect(out.every((x) => x === 0)).toBe(true);
    for (let i = 1; i < PREBUFFER_FRAMES; i++) m.push(1, frame(0.5));
    expect(m.pull(out)).toBe(1);
    expect(out[0]).toBeCloseTo(0.5);
  });

  it("mixes speakers and soft-clips", () => {
    const m = new Mixer();
    for (let i = 0; i < PREBUFFER_FRAMES; i++) { m.push(1, frame(0.4)); m.push(2, frame(0.3)); }
    const out = new Float32Array(128);
    m.pull(out);
    expect(out[0]).toBeCloseTo(0.7);
    const m2 = new Mixer();
    for (let i = 0; i < PREBUFFER_FRAMES; i++) { m2.push(1, frame(0.9)); m2.push(2, frame(0.9)); }
    m2.pull(out);
    expect(Math.abs(out[0]!)).toBeLessThan(1);
  });

  it("rebuffers after an underrun and caps latency", () => {
    const m = new Mixer();
    const out = new Float32Array(960);
    for (let i = 0; i < PREBUFFER_FRAMES; i++) m.push(1, frame(1));
    m.pull(out); m.pull(out);   // drains both frames
    m.pull(out);                // underrun -> silence
    expect(out.every((x) => x === 0)).toBe(true);
    for (let i = 0; i < MAX_QUEUE_FRAMES + 5; i++) m.push(1, frame(i === 0 ? 0.1 : 0.2));
    m.pull(out);
    // oldest frames were dropped, so the first sample is not the very first frame (0.1)
    expect(out[0]).toBeCloseTo(0.2);
  });

  it("handles quanta that straddle frame boundaries", () => {
    const m = new Mixer();
    m.push(1, new Float32Array([0.1, 0.2, 0.3, 0.4, 0.5]));
    m.push(1, new Float32Array([0.6, 0.7, 0.8, 0.9, 0.95]));
    const out = new Float32Array(4);
    m.pull(out);
    expect([...out].map((x) => +x.toFixed(2))).toEqual([0.1, 0.2, 0.3, 0.4]);
    m.pull(out);
    expect([...out].map((x) => +x.toFixed(2))).toEqual([0.5, 0.6, 0.7, 0.8]);
  });
});

describe("SeqFilter", () => {
  it("drops duplicates and late packets, tolerates u32 wrap", () => {
    const f = new SeqFilter();
    expect(f.accept(1, 10)).toBe(true);
    expect(f.accept(1, 10)).toBe(false);
    expect(f.accept(1, 9)).toBe(false);
    expect(f.accept(1, 12)).toBe(true);
    expect(f.accept(2, 1)).toBe(true);
    expect(f.accept(3, 0xfffffffe)).toBe(true);
    expect(f.accept(3, 1)).toBe(true);           // wrapped around u32: still "newer"
    expect(f.accept(3, 0xffffffff)).toBe(false); // behind
  });
});
