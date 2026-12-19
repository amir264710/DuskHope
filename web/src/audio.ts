import { FRAME_SAMPLES } from "./protocol";
import { SeqFilter } from "./jitter";
import captureUrl from "./capture-worklet.ts?worker&url";
import playUrl from "./play-worklet.ts?worker&url";

export type MicMode = "open" | "vad" | "ptt";

export function audioSupported(): boolean {
  return typeof AudioEncoder !== "undefined" && typeof AudioDecoder !== "undefined" && typeof AudioWorkletNode !== "undefined";
}

const HANGOVER_FRAMES = 15; // 300 ms

/** Microphone -> Opus encoder -> `onPacket`; remote Opus -> decoder -> worklet mixer -> speakers. */
export class Voice {
  private ctx!: AudioContext;
  private stream!: MediaStream;
  private capture!: AudioWorkletNode;
  private play!: AudioWorkletNode;
  private out!: GainNode;
  private encoder!: AudioEncoder;
  private decoders = new Map<number, AudioDecoder>();
  private filter = new SeqFilter();
  private ts = 0;
  private hang = 0;

  mode: MicMode = "vad";
  muted = false;
  deafened = false;
  ptt = false;
  /** RMS threshold for voice-activity detection (0..1). */
  vadThreshold = 0.015;
  level = 0;
  transmitting = false;
  lastHeard = new Map<number, number>();
  /** Counters, exposed as window.__dh for the browser e2e test. */
  stats = { sent: 0, received: 0, decoded: 0 };

  constructor(private onPacket: (opus: Uint8Array) => void) {}

  async start(): Promise<void> {
    this.stream = await navigator.mediaDevices.getUserMedia({
      audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1, sampleRate: 48000 },
    });
    this.ctx = new AudioContext({ sampleRate: 48000, latencyHint: "interactive" });
    await Promise.all([this.ctx.audioWorklet.addModule(captureUrl), this.ctx.audioWorklet.addModule(playUrl)]);

    this.out = this.ctx.createGain();
    this.play = new AudioWorkletNode(this.ctx, "duskhope-play", { numberOfInputs: 0, outputChannelCount: [2] });
    this.play.connect(this.out).connect(this.ctx.destination);

    this.encoder = new AudioEncoder({
      output: (chunk) => {
        const b = new Uint8Array(chunk.byteLength);
        chunk.copyTo(b);
        this.stats.sent++;
        this.onPacket(b);
      },
      error: (e) => console.error("encoder", e),
    });
    this.encoder.configure({
      codec: "opus", sampleRate: 48000, numberOfChannels: 1, bitrate: 32000,
      opus: { frameDuration: 20000, application: "voip", useinbandfec: true, packetlossperc: 8, usedtx: false, format: "opus" },
    } as AudioEncoderConfig);

    this.capture = new AudioWorkletNode(this.ctx, "duskhope-capture", { numberOfInputs: 1, numberOfOutputs: 0 });
    this.capture.port.onmessage = (e: MessageEvent<{ pcm: Float32Array; rms: number }>) => this.onMic(e.data.pcm, e.data.rms);
    this.ctx.createMediaStreamSource(this.stream).connect(this.capture);
    if (this.ctx.state === "suspended") await this.ctx.resume();
  }

  private onMic(pcm: Float32Array, rms: number): void {
    this.level = rms;
    let open: boolean;
    if (this.muted) open = false;
    else if (this.mode === "open") open = true;
    else if (this.mode === "ptt") open = this.ptt;
    else {
      if (rms >= this.vadThreshold) this.hang = HANGOVER_FRAMES;
      open = this.hang > 0;
      if (this.hang > 0) this.hang--;
    }
    this.transmitting = open;
    if (!open) return;
    const data = new AudioData({
      format: "f32-planar", sampleRate: 48000, numberOfFrames: FRAME_SAMPLES, numberOfChannels: 1,
      timestamp: this.ts, data: pcm as unknown as BufferSource,
    });
    this.ts += 20000;
    if (this.encoder.encodeQueueSize < 5) this.encoder.encode(data);
    data.close();
  }

  setDeafened(d: boolean): void {
    this.deafened = d;
    this.out.gain.value = d ? 0 : 1;
  }

  /** Feed one remote Opus frame. */
  receive(sender: number, seq: number, opus: Uint8Array): void {
    if (this.deafened || !this.filter.accept(sender, seq)) return;
    this.stats.received++;
    this.lastHeard.set(sender, performance.now());
    let dec = this.decoders.get(sender);
    if (!dec) {
      dec = new AudioDecoder({
        output: (a) => {
          const pcm = new Float32Array(a.numberOfFrames);
          a.copyTo(pcm, { planeIndex: 0, format: "f32-planar" });
          a.close();
          this.stats.decoded++;
          this.play.port.postMessage({ id: sender, pcm }, [pcm.buffer]);
        },
        error: (e) => console.error("decoder", e),
      });
      dec.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 1 });
      this.decoders.set(sender, dec);
    }
    // Skip frames when the decoder is backed up: stale audio is worse than a gap.
    if (dec.decodeQueueSize > 6) return;
    dec.decode(new EncodedAudioChunk({ type: "key", timestamp: seq * 20000, data: opus }));
  }

  forget(sender: number): void {
    this.decoders.get(sender)?.close();
    this.decoders.delete(sender);
    this.filter.forget(sender);
    this.lastHeard.delete(sender);
    this.play?.port.postMessage({ id: sender, drop: true });
  }

  isSpeaking(sender: number): boolean {
    const t = this.lastHeard.get(sender);
    return t !== undefined && performance.now() - t < 300;
  }

  stop(): void {
    this.stream?.getTracks().forEach((t) => t.stop());
    for (const d of this.decoders.values()) d.close();
    this.decoders.clear();
    if (this.encoder && this.encoder.state !== "closed") this.encoder.close();
    void this.ctx?.close();
  }
}
