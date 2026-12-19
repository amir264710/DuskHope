// AudioWorklet: mixes decoded frames from the main thread. Runs on the audio thread.
import { Mixer } from "./jitter";

declare const AudioWorkletProcessor: { new (): { port: MessagePort }; prototype: unknown };
declare function registerProcessor(name: string, ctor: unknown): void;

class PlayProcessor extends AudioWorkletProcessor {
  private mixer = new Mixer();

  constructor() {
    super();
    this.port.onmessage = (e: MessageEvent<{ id: number; pcm?: Float32Array; drop?: boolean }>) => {
      const m = e.data;
      if (m.drop) this.mixer.remove(m.id);
      else if (m.pcm) this.mixer.push(m.id, m.pcm);
    };
  }

  process(_in: Float32Array[][], outputs: Float32Array[][]): boolean {
    const ch = outputs[0]?.[0];
    if (ch) {
      this.mixer.pull(ch);
      const outs = outputs[0]!;
      for (let c = 1; c < outs.length; c++) outs[c]!.set(ch);
    }
    return true;
  }
}
registerProcessor("duskhope-play", PlayProcessor);
