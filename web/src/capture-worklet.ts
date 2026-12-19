// AudioWorklet: collects mic samples into 20 ms frames (960 @ 48 kHz) with their RMS level.
declare const AudioWorkletProcessor: { new (): { port: MessagePort }; prototype: unknown };
declare function registerProcessor(name: string, ctor: unknown): void;

const FRAME = 960;

class CaptureProcessor extends AudioWorkletProcessor {
  private buf = new Float32Array(FRAME);
  private n = 0;

  process(inputs: Float32Array[][]): boolean {
    const ch = inputs[0]?.[0];
    if (!ch) return true;
    let i = 0;
    while (i < ch.length) {
      const take = Math.min(FRAME - this.n, ch.length - i);
      this.buf.set(ch.subarray(i, i + take), this.n);
      this.n += take;
      i += take;
      if (this.n === FRAME) {
        let sum = 0;
        for (let k = 0; k < FRAME; k++) sum += this.buf[k]! * this.buf[k]!;
        const rms = Math.sqrt(sum / FRAME);
        const out = this.buf;
        this.port.postMessage({ pcm: out, rms }, [out.buffer]);
        this.buf = new Float32Array(FRAME);
        this.n = 0;
      }
    }
    return true;
  }
}
registerProcessor("duskhope-capture", CaptureProcessor);
