// Playback mixer with a tiny per-speaker jitter buffer. Pure logic (no Web Audio) so it is
// unit-testable; the AudioWorklet just calls `pull` every render quantum.

export const PREBUFFER_FRAMES = 2; // 40 ms before a speaker starts playing
export const MAX_QUEUE_FRAMES = 8; // beyond this we drop the oldest (latency cap)

class Speaker {
  frames: Float32Array[] = [];
  cur: Float32Array | null = null;
  off = 0;
  playing = false;
  queued = 0;
}

export class Mixer {
  private speakers = new Map<number, Speaker>();

  push(id: number, frame: Float32Array): void {
    let s = this.speakers.get(id);
    if (!s) this.speakers.set(id, (s = new Speaker()));
    s.frames.push(frame);
    s.queued += frame.length;
    while (s.frames.length > MAX_QUEUE_FRAMES) {
      s.queued -= s.frames.shift()!.length;
    }
  }

  remove(id: number): void {
    this.speakers.delete(id);
  }

  /** Fill `out` with the sum of all speakers (silence when idle). Returns number of active speakers. */
  pull(out: Float32Array): number {
    out.fill(0);
    let active = 0;
    for (const [id, s] of this.speakers) {
      if (!s.playing) {
        if (s.frames.length >= PREBUFFER_FRAMES) s.playing = true;
        else continue;
      }
      let o = 0;
      while (o < out.length) {
        if (!s.cur) {
          s.cur = s.frames.shift() ?? null;
          s.off = 0;
          if (!s.cur) {
            // Underrun: stop and rebuffer instead of stuttering through a dry queue.
            s.playing = false;
            break;
          }
          s.queued -= s.cur.length;
        }
        const n = Math.min(out.length - o, s.cur.length - s.off);
        for (let i = 0; i < n; i++) out[o + i]! += s.cur[s.off + i]!;
        o += n;
        s.off += n;
        if (s.off >= s.cur.length) s.cur = null;
      }
      active++;
      if (!s.playing && s.frames.length === 0 && !s.cur) {
        // Fully drained speaker: forget it so idle users cost nothing.
        this.speakers.delete(id);
      }
    }
    // Soft clip so many simultaneous speakers can't produce harsh digital clipping.
    for (let i = 0; i < out.length; i++) {
      const x = out[i]!;
      if (x > 1 || x < -1) out[i] = Math.tanh(x);
    }
    return active;
  }
}

/** Tracks the highest seq per speaker and rejects stale/duplicate datagrams (u32 wrap aware). */
export class SeqFilter {
  private last = new Map<number, number>();

  accept(sender: number, seq: number): boolean {
    const prev = this.last.get(sender);
    if (prev !== undefined) {
      const d = (seq - prev) >>> 0;
      // d == 0 duplicate; d > 2^31 means "behind" in modular arithmetic.
      if (d === 0 || d > 0x80000000) return false;
    }
    this.last.set(sender, seq);
    return true;
  }

  forget(sender: number): void {
    this.last.delete(sender);
  }
}
