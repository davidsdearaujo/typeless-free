//! Microphone capture, delivered as 16 kHz mono.

use anyhow::{anyhow, bail, Context, Result};
use common::SAMPLE_RATE;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Peaks below this are a muted or blocked microphone, not speech.
const SILENCE: f32 = 0.002;

/// What the overlay shows about the running recording.
#[derive(Default)]
pub struct Meter {
    /// Current loudness, 0 to 1, as f32 bits.
    pub level: AtomicU32,
    /// False until there is any sound at all. A Bluetooth microphone sends
    /// nothing or zeros while it connects, and a muted one sends zeros forever.
    pub hearing: AtomicBool,
}

pub struct Recording {
    /// Name of the microphone.
    pub microphone: String,
    stream: cpal::Stream,
    samples: Arc<Mutex<Vec<f32>>>,
    rate: u32,
}

pub fn microphones() -> Vec<String> {
    let Ok(devices) = cpal::default_host().input_devices() else { return Vec::new() };
    devices.filter_map(|d| Some(d.description().ok()?.name().to_owned())).collect()
}

impl Recording {
    pub fn start(microphone: &str, meter: Arc<Meter>) -> Result<Self> {
        meter.level.store(0, Ordering::Relaxed);
        meter.hearing.store(false, Ordering::Relaxed);
        let host = cpal::default_host();
        let chosen = (!microphone.is_empty())
            .then(|| host.input_devices().ok()?.find(|d| d.description().is_ok_and(|n| n.name() == microphone)))
            .flatten();
        let device = chosen.or_else(|| host.default_input_device()).context("no microphone found")?;
        let config = device.default_input_config().map_err(|e| anyhow!("cannot open the microphone: {e}"))?;

        let samples = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink { samples: samples.clone(), channels: config.channels() as usize, meter };
        let rate = config.sample_rate();
        let format = config.sample_format();
        let config: StreamConfig = config.into();
        let stream = match format {
            SampleFormat::F32 => sink.open::<f32>(&device, config),
            SampleFormat::I16 => sink.open::<i16>(&device, config),
            SampleFormat::I32 => sink.open::<i32>(&device, config),
            SampleFormat::U8 => sink.open::<u8>(&device, config),
            other => bail!("unsupported microphone format {other}"),
        }?;
        stream.play().map_err(|e| anyhow!("cannot start the microphone: {e}"))?;
        let microphone = device.description().map_or_else(|_| "the microphone".into(), |d| d.name().to_owned());
        Ok(Self { microphone, stream, samples, rate })
    }

    /// `None` if nothing but silence was recorded.
    pub fn finish(self) -> Option<Vec<i16>> {
        drop(self.stream);
        let samples = std::mem::take(&mut *self.samples.lock().unwrap());
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        if peak < SILENCE {
            return None;
        }
        let pcm = resample(&samples, self.rate, SAMPLE_RATE);
        Some(pcm.into_iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16).collect())
    }
}

struct Sink {
    samples: Arc<Mutex<Vec<f32>>>,
    channels: usize,
    meter: Arc<Meter>,
}

impl Sink {
    fn open<T>(self, device: &cpal::Device, config: StreamConfig) -> Result<cpal::Stream>
    where
        T: SizedSample + Send + 'static,
        f32: FromSample<T>,
    {
        let on_data = move |data: &[T], _: &_| self.receive(data);
        device
            .build_input_stream(config, on_data, |e| eprintln!("microphone: {e}"), None)
            .map_err(|e| anyhow!("cannot open the microphone: {e}"))
    }

    fn receive<T: Sample>(&self, data: &[T])
    where
        f32: FromSample<T>,
    {
        let mut samples = self.samples.lock().unwrap();
        let start = samples.len();
        samples.extend(
            data.chunks_exact(self.channels)
                .map(|frame| frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / self.channels as f32),
        );
        let new = &samples[start..];
        let rms = (new.iter().map(|s| s * s).sum::<f32>() / new.len().max(1) as f32).sqrt();
        // Speech sits around -40 to -12 dB. Spread that over the meter.
        let level = ((20.0 * rms.max(1e-6).log10() + 50.0) / 38.0).clamp(0.0, 1.0);
        self.meter.level.store(level.to_bits(), Ordering::Relaxed);
        // Even a quiet room is not exactly zero.
        if rms > 0.0 {
            self.meter.hearing.store(true, Ordering::Relaxed);
        }
    }
}

/// Windowed-sinc resampling. Plain decimation would fold high frequencies into
/// the speech band and hurt recognition.
fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return input.to_vec();
    }
    const ZEROS: f64 = 16.0;
    const STEPS: f64 = 256.0;
    let table: Vec<f32> = (0..=(ZEROS * STEPS) as usize + 1)
        .map(|i| {
            let x = i as f64 / STEPS;
            if x >= ZEROS {
                return 0.0;
            }
            let sinc = if x == 0.0 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            (sinc * (std::f64::consts::FRAC_PI_2 * x / ZEROS).cos().powi(2)) as f32
        })
        .collect();

    let ratio = from as f64 / to as f64;
    let cutoff = (1.0 / ratio).min(1.0) * 0.94;
    let reach = ZEROS / cutoff;
    (0..(input.len() as f64 / ratio) as usize)
        .map(|i| {
            let center = i as f64 * ratio;
            let first = (center - reach).ceil().max(0.0) as usize;
            let last = ((center + reach) as usize).min(input.len() - 1);
            let sum: f32 =
                (first..=last).map(|n| input[n] * table[((n as f64 - center).abs() * cutoff * STEPS) as usize]).sum();
            sum * cutoff as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, rate: u32) -> Vec<f32> {
        (0..rate).map(|i| (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() as f32).collect()
    }
    fn rms(s: &[f32]) -> f32 {
        let s = &s[s.len() / 4..s.len() * 3 / 4];
        (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
    }

    #[test]
    fn hears_only_once_there_is_sound() {
        let meter = Arc::new(Meter::default());
        let sink = Sink { samples: Default::default(), channels: 1, meter: meter.clone() };
        sink.receive(&[0i16; 480]);
        assert!(!meter.hearing.load(Ordering::Relaxed));
        // The faintest noise a 16-bit microphone can report.
        sink.receive(&[0i16, 1, 0, -1]);
        assert!(meter.hearing.load(Ordering::Relaxed));
        sink.receive(&[0i16; 480]);
        assert!(meter.hearing.load(Ordering::Relaxed));
        assert_eq!(sink.samples.lock().unwrap().len(), 964);
    }

    #[test]
    fn keeps_speech_and_removes_aliases() {
        for rate in [8_000, 44_100, 48_000] {
            let out = resample(&tone(1000.0, rate), rate, 16_000);
            assert!((out.len() as i64 - 16_000).abs() <= 1, "{rate}: {}", out.len());
            assert!((rms(&out) - 0.707).abs() < 0.02, "{rate}: {}", rms(&out));
        }
        assert!(rms(&resample(&tone(12_000.0, 48_000), 48_000, 16_000)) < 0.01);
    }
}
