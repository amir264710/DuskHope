//! Device I/O via cpal (WASAPI on Windows). Everything inside the audio callbacks is
//! allocation-light and lock-short; the heavy lifting (Opus, crypto) happens on other threads.

use std::{collections::VecDeque, sync::Arc};

use anyhow::{bail, Context};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::Sender;
use duskhope_protocol::FRAME_SAMPLES;
use parking_lot::Mutex;

use crate::mixer::Mixer;

/// Streaming linear resampler to 48 kHz mono with channel downmix.
struct MonoIn {
    step: f64,
    pos: f64,
    buf: Vec<f32>,
}

impl MonoIn {
    fn new(rate: u32) -> Self {
        Self { step: rate as f64 / 48_000.0, pos: 0.0, buf: Vec::new() }
    }

    fn process(&mut self, data: &[f32], ch: usize, out: &mut Vec<f32>) {
        let inv = 1.0 / ch as f32;
        if self.step == 1.0 {
            out.extend(data.chunks_exact(ch).map(|f| f.iter().sum::<f32>() * inv));
            return;
        }
        self.buf.extend(data.chunks_exact(ch).map(|f| f.iter().sum::<f32>() * inv));
        while self.pos + 1.0 < self.buf.len() as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            out.push(self.buf[i] * (1.0 - t) + self.buf[i + 1] * t);
            self.pos += self.step;
        }
        let used = self.pos as usize;
        self.buf.drain(..used);
        self.pos -= used as f64;
    }
}

pub fn start_capture(frames: Sender<Vec<f32>>) -> anyhow::Result<cpal::Stream> {
    let dev = cpal::default_host().default_input_device().context("no microphone found")?;
    let cfg = dev.default_input_config().map_err(|e| anyhow::anyhow!("{e}"))?;
    if cfg.sample_format() != cpal::SampleFormat::F32 {
        bail!("unsupported microphone sample format {:?}", cfg.sample_format());
    }
    let ch = cfg.channels() as usize;
    let mut rs = MonoIn::new(cfg.sample_rate());
    let mut acc: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES * 4);
    let stream = dev
        .build_input_stream(
            cfg.config(),
            move |data: &[f32], _| {
                rs.process(data, ch, &mut acc);
                while acc.len() >= FRAME_SAMPLES {
                    let frame: Vec<f32> = acc.drain(..FRAME_SAMPLES).collect();
                    let _ = frames.try_send(frame);
                }
            },
            |e| tracing::error!("capture stream error: {e}"),
            None,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    stream.play().map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(stream)
}

pub fn start_playback(
    mixer: Arc<Mutex<Mixer>>,
    deafened: Arc<std::sync::atomic::AtomicBool>,
) -> anyhow::Result<cpal::Stream> {
    let dev = cpal::default_host().default_output_device().context("no speakers found")?;
    let cfg = dev.default_output_config().map_err(|e| anyhow::anyhow!("{e}"))?;
    if cfg.sample_format() != cpal::SampleFormat::F32 {
        bail!("unsupported output sample format {:?}", cfg.sample_format());
    }
    let ch = cfg.channels() as usize;
    let step = 48_000.0 / cfg.sample_rate() as f64;
    let mut src: VecDeque<[f32; 2]> = VecDeque::new();
    let mut pos = 0f64;
    let mut frame = vec![0f32; FRAME_SAMPLES * 2];

    let stream = dev
        .build_output_stream(
            cfg.config(),
            move |out: &mut [f32], _| {
                let deaf = deafened.load(std::sync::atomic::Ordering::Relaxed);
                for dst in out.chunks_exact_mut(ch) {
                    while src.len() < 2 {
                        mixer.lock().mix_frame(&mut frame);
                        src.extend(frame.chunks_exact(2).map(|f| [f[0], f[1]]));
                    }
                    let t = pos as f32;
                    let (a, b) = (src[0], src[1]);
                    let l = a[0] * (1.0 - t) + b[0] * t;
                    let r = a[1] * (1.0 - t) + b[1] * t;
                    pos += step;
                    while pos >= 1.0 {
                        src.pop_front();
                        pos -= 1.0;
                    }
                    let (l, r) = if deaf { (0.0, 0.0) } else { (l, r) };
                    match ch {
                        1 => dst[0] = (l + r) * 0.5,
                        _ => {
                            dst[0] = l;
                            dst[1] = r;
                            dst[2..].fill(0.0);
                        }
                    }
                }
            },
            |e| tracing::error!("playback stream error: {e}"),
            None,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    stream.play().map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(stream)
}
