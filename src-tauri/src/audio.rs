use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use std::path::Path;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use tinyvoice_core::audio::AudioNormalizer;

pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices.filter_map(|d| d.name().ok()).collect()
}

pub struct CaptureHandle {
    _stream: Stream,
}

/// Start capturing microphone audio, normalizing to 16 kHz mono f32 chunks sent on `tx`.
pub fn start_capture(
    device_name: Option<&str>,
    tx: SyncSender<Vec<f32>>,
) -> Result<CaptureHandle, String> {
    let host = cpal::default_host();
    let device = match device_name.filter(|n| !n.trim().is_empty()) {
        Some(target) => host
            .input_devices()
            .map_err(|e| format!("enumerate microphones: {e}"))?
            .find(|d| d.name().ok().as_deref() == Some(target))
            .ok_or_else(|| format!("microphone not found: {target}"))?,
        None => host
            .default_input_device()
            .ok_or_else(|| "no default microphone detected".to_string())?,
    };

    let supported = device
        .default_input_config()
        .map_err(|e| format!("microphone config: {e}"))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let rate = config.sample_rate.0;
    let channels = config.channels as usize;

    // Pick a supported AudioNormalizer rate/channel count when possible.
    let supported_rate = matches!(rate, 16_000 | 44_100 | 48_000);
    // CoreAudio can return other rates. Use the existing resampling path for those.
    let norm_rate = if supported_rate || cfg!(target_os = "macos") {
        rate
    } else {
        return Err(format!(
            "unsupported microphone sample rate {rate} Hz (need 16, 44.1, or 48 kHz)"
        ));
    };
    let norm_channels = if matches!(channels, 1 | 2) {
        channels
    } else {
        channels.max(1)
    };
    let use_direct_normalizer = supported_rate && matches!(norm_channels, 1 | 2);
    let normalizer = Arc::new(Mutex::new(if use_direct_normalizer {
        Some(AudioNormalizer::new(norm_rate, norm_channels).map_err(|e| e.to_string())?)
    } else {
        None
    }));

    let err_fn = |err| {
        eprintln!("TinyVoice audio stream error: {err}");
    };

    let stream = match sample_format {
        SampleFormat::F32 => {
            let norm = Arc::clone(&normalizer);
            let tx_cb = tx.clone();
            let mut accum = Vec::<f32>::with_capacity(4096);
            device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    push_f32_callback(data, channels, norm_rate, &norm, &mut accum, &tx_cb);
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let norm = Arc::clone(&normalizer);
            let tx_cb = tx.clone();
            let mut accum = Vec::<f32>::with_capacity(4096);
            device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    let f32_buf: Vec<f32> = data
                        .iter()
                        .map(|s| (*s as f32 / 32768.0).clamp(-1.0, 1.0))
                        .collect();
                    push_f32_callback(&f32_buf, channels, norm_rate, &norm, &mut accum, &tx_cb);
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let norm = Arc::clone(&normalizer);
            let tx_cb = tx.clone();
            let mut accum = Vec::<f32>::with_capacity(4096);
            device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    let f32_buf: Vec<f32> = data
                        .iter()
                        .map(|s| ((*s as f32 - 32768.0) / 32768.0).clamp(-1.0, 1.0))
                        .collect();
                    push_f32_callback(&f32_buf, channels, norm_rate, &norm, &mut accum, &tx_cb);
                },
                err_fn,
                None,
            )
        }
        other => return Err(format!("unsupported sample format: {other:?}")),
    }
    .map_err(|e| format!("open microphone stream: {e}"))?;

    stream
        .play()
        .map_err(|e| format!("start microphone stream: {e}"))?;

    Ok(CaptureHandle { _stream: stream })
}

fn push_f32_callback(
    raw: &[f32],
    channels: usize,
    rate: u32,
    normalizer: &Arc<Mutex<Option<AudioNormalizer>>>,
    accum: &mut Vec<f32>,
    tx: &SyncSender<Vec<f32>>,
) {
    let chunk_16k = if let Ok(mut guard) = normalizer.lock() {
        if let Some(norm) = guard.as_mut() {
            let clamped: Vec<f32> = raw.iter().map(|s| s.clamp(-1.0, 1.0)).collect();
            let max_chunk = rate as usize * channels;
            let mut out = Vec::new();
            for part in clamped.chunks(max_chunk.max(channels)) {
                if let Ok(converted) = norm.push_f32(part) {
                    out.extend(converted);
                }
            }
            out
        } else {
            // Downmix >2 channels to mono by averaging frames, then simple linear step.
            let frames = raw.len() / channels.max(1);
            let mono: Vec<f32> = (0..frames)
                .map(|i| {
                    let sum: f32 = (0..channels).map(|c| raw[i * channels + c]).sum();
                    (sum / channels as f32).clamp(-1.0, 1.0)
                })
                .collect();
            if rate == 16_000 {
                mono
            } else {
                let ratio = rate as f64 / 16_000.0;
                let out_len = ((mono.len() as f64) / ratio) as usize;
                (0..out_len)
                    .map(|i| {
                        let idx = (i as f64 * ratio) as usize;
                        mono.get(idx).copied().unwrap_or(0.0)
                    })
                    .collect()
            }
        }
    } else {
        return;
    };

    accum.extend(chunk_16k);
    while accum.len() >= 1_600 {
        let piece: Vec<f32> = accum.drain(..1_600).collect();
        let _ = tx.try_send(piece);
    }
}

/// Decode a WAV file into 16 kHz mono f32 samples using `AudioNormalizer`.
pub fn load_wav_16k_mono(path: &Path) -> Result<Vec<f32>, String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| format!("open WAV: {e}"))?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    let rate = spec.sample_rate;
    let samples_f32: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|r| r.map(|s| s.clamp(-1.0, 1.0)).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            let max_val = (1i64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
            reader
                .samples::<i32>()
                .map(|r| {
                    r.map(|s| (s as f32 / max_val).clamp(-1.0, 1.0))
                        .map_err(|e| e.to_string())
                })
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    if matches!(rate, 16_000 | 44_100 | 48_000) && matches!(channels, 1 | 2) {
        let mut norm = AudioNormalizer::new(rate, channels).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for part in samples_f32.chunks(rate as usize * channels) {
            out.extend(norm.push_f32(part).map_err(|e| e.to_string())?);
        }
        return Ok(out);
    }

    // Generic fallback for other WAV sample rates (e.g., 8 kHz, 22.05 kHz, 24 kHz, 32 kHz).
    let frames = samples_f32.len() / channels.max(1);
    let mono: Vec<f32> = (0..frames)
        .map(|i| {
            let sum: f32 = (0..channels).map(|c| samples_f32[i * channels + c]).sum();
            (sum / channels as f32).clamp(-1.0, 1.0)
        })
        .collect();
    if rate == 16_000 {
        return Ok(mono);
    }
    let ratio = rate as f64 / 16_000.0;
    let out_len = ((mono.len() as f64) / ratio).round() as usize;
    let mut resampled = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = mono.get(idx).copied().unwrap_or(0.0);
        let b = mono.get(idx + 1).copied().unwrap_or(a);
        resampled.push(a + (b - a) * frac);
    }
    Ok(resampled)
}
