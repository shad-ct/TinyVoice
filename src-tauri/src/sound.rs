use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use std::f32::consts::PI;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

static TEMP_WAV_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundCue {
    Start,
    Stop,
    Cancel,
}

#[derive(Clone, Copy)]
struct NoteSpec {
    freq_hz: f32,
    start_ms: f32,
    end_ms: f32,
    gain: f32,
    fade_in_ms: f32,
    fade_out_ms: f32,
}

fn cue_spec(cue: SoundCue) -> (f32, f32, &'static [NoteSpec]) {
    // (total_ms, peak_gain, notes)
    match cue {
        SoundCue::Start => (
            110.0,
            0.18,
            &[
                NoteSpec {
                    freq_hz: 520.0,
                    start_ms: 0.0,
                    end_ms: 56.0,
                    gain: 0.85,
                    fade_in_ms: 7.0,
                    fade_out_ms: 18.0,
                },
                NoteSpec {
                    freq_hz: 780.0,
                    start_ms: 46.0,
                    end_ms: 110.0,
                    gain: 1.0,
                    fade_in_ms: 7.0,
                    fade_out_ms: 24.0,
                },
            ],
        ),
        SoundCue::Stop => (
            120.0,
            0.18,
            &[
                NoteSpec {
                    freq_hz: 740.0,
                    start_ms: 0.0,
                    end_ms: 58.0,
                    gain: 0.95,
                    fade_in_ms: 8.0,
                    fade_out_ms: 20.0,
                },
                NoteSpec {
                    freq_hz: 500.0,
                    start_ms: 48.0,
                    end_ms: 120.0,
                    gain: 0.90,
                    fade_in_ms: 8.0,
                    fade_out_ms: 28.0,
                },
            ],
        ),
        SoundCue::Cancel => (
            80.0,
            0.15,
            &[
                NoteSpec {
                    freq_hz: 340.0,
                    start_ms: 0.0,
                    end_ms: 42.0,
                    gain: 0.95,
                    fade_in_ms: 5.0,
                    fade_out_ms: 14.0,
                },
                NoteSpec {
                    freq_hz: 240.0,
                    start_ms: 34.0,
                    end_ms: 80.0,
                    gain: 0.80,
                    fade_in_ms: 5.0,
                    fade_out_ms: 22.0,
                },
            ],
        ),
    }
}

fn raised_cosine_envelope(t_ms: f32, duration_ms: f32, fade_in_ms: f32, fade_out_ms: f32) -> f32 {
    if t_ms <= 0.0 || t_ms >= duration_ms || duration_ms <= 0.0 {
        return 0.0;
    }
    let fi = fade_in_ms.min(duration_ms * 0.5);
    let fo = fade_out_ms.min(duration_ms * 0.5);
    let attack = if fi > 0.0 && t_ms < fi {
        0.5 * (1.0 - (PI * t_ms / fi).cos())
    } else {
        1.0
    };
    let release = if fo > 0.0 && t_ms > duration_ms - fo {
        let rem = duration_ms - t_ms;
        0.5 * (1.0 - (PI * rem / fo).cos())
    } else {
        1.0
    };
    attack * release
}

/// Synthesize mono f32 PCM samples in [-1.0, 1.0] at `sample_rate`.
pub fn synthesize(cue: SoundCue, sample_rate: u32) -> Vec<f32> {
    let sr = sample_rate.max(8_000) as f32;
    let (total_ms, target_peak, notes) = cue_spec(cue);
    let len = ((total_ms / 1000.0) * sr).round().max(1.0) as usize;
    let mut out = vec![0.0f32; len];

    for note in notes {
        let dur_ms = (note.end_ms - note.start_ms).max(1.0);
        let start_idx = ((note.start_ms / 1000.0) * sr).round() as usize;
        let end_idx = (((note.end_ms / 1000.0) * sr).round() as usize).min(len);
        for (i, sample) in out
            .iter_mut()
            .enumerate()
            .take(end_idx)
            .skip(start_idx)
        {
            let t_ms = (i as f32 / sr) * 1000.0 - note.start_ms;
            let env = raised_cosine_envelope(t_ms, dur_ms, note.fade_in_ms, note.fade_out_ms);
            let t_s = t_ms / 1000.0;
            let phase = 2.0 * PI * note.freq_hz * t_s;
            // Subtle 2nd harmonic adds warmth without sounding harsh or synthetic.
            let tone = phase.sin() + 0.12 * (2.0 * phase).sin();
            *sample += tone * env * note.gain;
        }
    }

    let peak = out
        .iter()
        .fold(0.0f32, |acc, s| acc.max(s.abs()));
    if peak > 1e-6 {
        let scale = target_peak / peak;
        for s in &mut out {
            *s = (*s * scale).clamp(-1.0, 1.0);
        }
    }
    out
}

/// Encode mono f32 samples into a standard 44-byte RIFF/WAVE PCM16 byte buffer.
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let byte_rate = sample_rate.saturating_mul(2);
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);

    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36u32.saturating_add(data_bytes)).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align (1 * 16/8)
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    for &s in samples {
        let clamped = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let pcm = (clamped * i16::MAX as f32).round() as i16;
        buf.extend_from_slice(&pcm.to_le_bytes());
    }
    buf
}

fn play_via_cpal(cue: SoundCue) -> Result<(), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("output config: {e}"))?;
    let sample_format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let sample_rate = config.sample_rate.0.max(8_000);
    let channels = (config.channels as usize).max(1);

    let mut samples = synthesize(cue, sample_rate);
    // Append ~45 ms silence tail so ALSA/PipeWire drains before the stream drops.
    let pad_frames = (sample_rate as f32 * 0.045).round() as usize;
    samples.resize(samples.len() + pad_frames, 0.0);
    let total_frames = samples.len();
    let play_ms = ((total_frames as f32 / sample_rate as f32) * 1000.0).ceil() as u64;

    let samples = Arc::new(samples);
    let cursor = Arc::new(AtomicUsize::new(0));
    let err_fn = |_| {};

    let stream = match sample_format {
        SampleFormat::F32 => {
            let s = Arc::clone(&samples);
            let c = Arc::clone(&cursor);
            device.build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    for frame in data.chunks_mut(channels) {
                        let idx = c.fetch_add(1, Ordering::Relaxed);
                        let v = s.get(idx).copied().unwrap_or(0.0);
                        for ch in frame.iter_mut() {
                            *ch = v;
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let s = Arc::clone(&samples);
            let c = Arc::clone(&cursor);
            device.build_output_stream(
                &config,
                move |data: &mut [i16], _| {
                    for frame in data.chunks_mut(channels) {
                        let idx = c.fetch_add(1, Ordering::Relaxed);
                        let v = (s.get(idx).copied().unwrap_or(0.0).clamp(-1.0, 1.0)
                            * i16::MAX as f32)
                            .round() as i16;
                        for ch in frame.iter_mut() {
                            *ch = v;
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let s = Arc::clone(&samples);
            let c = Arc::clone(&cursor);
            device.build_output_stream(
                &config,
                move |data: &mut [u16], _| {
                    for frame in data.chunks_mut(channels) {
                        let idx = c.fetch_add(1, Ordering::Relaxed);
                        let norm = s.get(idx).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
                        let v = ((norm * 0.5 + 0.5) * u16::MAX as f32).round() as u16;
                        for ch in frame.iter_mut() {
                            *ch = v;
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        other => return Err(format!("unsupported sample format: {other:?}")),
    }
    .map_err(|e| format!("build output stream: {e}"))?;

    stream.play().map_err(|e| format!("play stream: {e}"))?;
    let wait_ms = play_ms.saturating_add(50).min(600);
    let step = Duration::from_millis(10);
    let mut waited = 0u64;
    while waited < wait_ms {
        thread::sleep(step);
        waited += 10;
        if cursor.load(Ordering::Relaxed) >= total_frames && waited >= play_ms {
            break;
        }
    }
    drop(stream);
    Ok(())
}

#[cfg(target_os = "linux")]
fn play_via_cli(cue: SoundCue) {
    let samples = synthesize(cue, 44_100);
    let wav = encode_wav_pcm16(&samples, 44_100);
    let seq = TEMP_WAV_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("tinyvoice-cue-{}-{seq}.wav", std::process::id()));
    let write_ok = std::fs::File::create(&path)
        .and_then(|mut f| f.write_all(&wav))
        .is_ok();
    if !write_ok {
        return;
    }

    for player in ["paplay", "pw-play", "aplay"] {
        let status = Command::new(player)
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.is_ok_and(|s| s.success()) {
            break;
        }
    }
    let _ = std::fs::remove_file(&path);
}

#[cfg(target_os = "macos")]
fn play_via_cli(cue: SoundCue) {
    let samples = synthesize(cue, 44_100);
    let wav = encode_wav_pcm16(&samples, 44_100);
    let seq = TEMP_WAV_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("tinyvoice-cue-{}-{seq}.wav", std::process::id()));
    if std::fs::File::create(&path)
        .and_then(|mut f| f.write_all(&wav))
        .is_ok()
    {
        let _ = Command::new("afplay")
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
fn play_via_cli(_cue: SoundCue) {}

/// Play a subtle chime non-blockingly on a detached thread. Never panics.
pub fn play(cue: SoundCue) {
    let _ = thread::Builder::new()
        .name("tinyvoice-sound".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(|| {
                if play_via_cpal(cue).is_err() {
                    play_via_cli(cue);
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesize_produces_finite_unclipped_expected_duration() {
        let sr = 48_000u32;
        for (cue, expected_ms) in [
            (SoundCue::Start, 110.0f32),
            (SoundCue::Stop, 120.0f32),
            (SoundCue::Cancel, 80.0f32),
        ] {
            let samples = synthesize(cue, sr);
            let expected_len = ((expected_ms / 1000.0) * sr as f32).round() as usize;
            assert_eq!(samples.len(), expected_len, "duration mismatch for {cue:?}");
            let mut max_abs = 0.0f32;
            for &s in &samples {
                assert!(s.is_finite(), "non-finite sample in {cue:?}");
                assert!(s.abs() <= 0.25, "cue {cue:?} too loud: {s}");
                max_abs = max_abs.max(s.abs());
            }
            assert!(max_abs >= 0.14 && max_abs <= 0.19, "unexpected peak {max_abs} for {cue:?}");
            assert!(samples[0].abs() < 1e-4, "click at start of {cue:?}");
            assert!(samples[samples.len() - 1].abs() < 1e-4, "click at end of {cue:?}");
        }
    }

    #[test]
    fn encode_wav_pcm16_writes_valid_44_byte_header() {
        let sr = 44_100u32;
        let samples = synthesize(SoundCue::Start, sr);
        let wav = encode_wav_pcm16(&samples, sr);
        let expected_data_len = samples.len() * 2;
        assert_eq!(wav.len(), 44 + expected_data_len);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(wav[4..8].try_into().unwrap()),
            36 + expected_data_len as u32
        );
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1); // PCM
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1); // mono
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), sr);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), sr * 2);
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()),
            expected_data_len as u32
        );
    }

    #[test]
    fn encode_wav_sanitizes_non_finite_and_out_of_range() {
        let wav = encode_wav_pcm16(&[f32::NAN, f32::INFINITY, 2.5, -2.5], 16_000);
        let p0 = i16::from_le_bytes(wav[44..46].try_into().unwrap());
        let p1 = i16::from_le_bytes(wav[46..48].try_into().unwrap());
        let p2 = i16::from_le_bytes(wav[48..50].try_into().unwrap());
        let p3 = i16::from_le_bytes(wav[50..52].try_into().unwrap());
        assert_eq!(p0, 0);
        assert_eq!(p1, 0);
        assert_eq!(p2, i16::MAX);
        assert_eq!(p3, -i16::MAX);
    }
}
