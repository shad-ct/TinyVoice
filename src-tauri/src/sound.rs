use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use std::f32::consts::PI;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Write;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Command, Stdio};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;

#[cfg(any(target_os = "linux", target_os = "macos"))]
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

#[derive(Default)]
struct Playback {
    current: Option<Vec<f32>>,
    cursor: usize,
    pending: Option<Vec<f32>>,
}

type PlaybackState = Arc<Mutex<Playback>>;

/// Keeps one output stream open so cues start immediately instead of reopening the
/// audio device on every toggle. The callback drains silence while idle.
struct AudioEngine {
    _stream: cpal::Stream,
    playback: PlaybackState,
    sample_rate: u32,
}

impl AudioEngine {
    fn new() -> Result<Self, String> {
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
        let playback: PlaybackState = Arc::new(Mutex::new(Playback::default()));
        let err_fn = |_| {};

        let stream = match sample_format {
            SampleFormat::F32 => {
                let state = Arc::clone(&playback);
                device.build_output_stream(
                    &config,
                    move |data: &mut [f32], _| {
                        let Ok(mut state) = state.lock() else { return };
                        if let Some(next) = state.pending.take() {
                            state.current = Some(next);
                            state.cursor = 0;
                        }
                        let mut cursor = state.cursor;
                        let mut finished = false;
                        for frame in data.chunks_mut(channels) {
                            let v = if finished {
                                0.0
                            } else {
                                match state.current.as_ref() {
                                    Some(samples) if cursor < samples.len() => {
                                        let v = samples[cursor];
                                        cursor += 1;
                                        v
                                    }
                                    Some(_) => {
                                        finished = true;
                                        0.0
                                    }
                                    None => 0.0,
                                }
                            };
                            for ch in frame.iter_mut() {
                                *ch = v;
                            }
                        }
                        state.cursor = cursor;
                        if finished {
                            state.current = None;
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::I16 => {
                let state = Arc::clone(&playback);
                device.build_output_stream(
                    &config,
                    move |data: &mut [i16], _| {
                        let Ok(mut state) = state.lock() else { return };
                        if let Some(next) = state.pending.take() {
                            state.current = Some(next);
                            state.cursor = 0;
                        }
                        let mut cursor = state.cursor;
                        let mut finished = false;
                        for frame in data.chunks_mut(channels) {
                            let v = if finished {
                                0.0
                            } else {
                                match state.current.as_ref() {
                                    Some(samples) if cursor < samples.len() => {
                                        let v = samples[cursor];
                                        cursor += 1;
                                        v
                                    }
                                    Some(_) => {
                                        finished = true;
                                        0.0
                                    }
                                    None => 0.0,
                                }
                            };
                            let pcm = (v.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
                            for ch in frame.iter_mut() {
                                *ch = pcm;
                            }
                        }
                        state.cursor = cursor;
                        if finished {
                            state.current = None;
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::U16 => {
                let state = Arc::clone(&playback);
                device.build_output_stream(
                    &config,
                    move |data: &mut [u16], _| {
                        let Ok(mut state) = state.lock() else { return };
                        if let Some(next) = state.pending.take() {
                            state.current = Some(next);
                            state.cursor = 0;
                        }
                        let mut cursor = state.cursor;
                        let mut finished = false;
                        for frame in data.chunks_mut(channels) {
                            let v = if finished {
                                0.0
                            } else {
                                match state.current.as_ref() {
                                    Some(samples) if cursor < samples.len() => {
                                        let v = samples[cursor];
                                        cursor += 1;
                                        v
                                    }
                                    Some(_) => {
                                        finished = true;
                                        0.0
                                    }
                                    None => 0.0,
                                }
                            };
                            let pcm = ((v.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32).round()
                                as u16;
                            for ch in frame.iter_mut() {
                                *ch = pcm;
                            }
                        }
                        state.cursor = cursor;
                        if finished {
                            state.current = None;
                        }
                    },
                    err_fn,
                    None,
                )
            }
            other => return Err(format!("unsupported sample format: {other:?}")),
        }
        .map_err(|e| format!("build output stream: {e}"))?;

        stream
            .play()
            .map_err(|e| format!("play stream: {e}"))?;
        Ok(Self {
            _stream: stream,
            playback,
            sample_rate,
        })
    }

    fn play(&self, cue: SoundCue) {
        let samples = synthesize(cue, self.sample_rate);
        if let Ok(mut state) = self.playback.lock() {
            state.pending = Some(samples);
        }
    }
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

#[cfg(target_os = "windows")]
#[link(name = "winmm")]
unsafe extern "system" {
    fn PlaySoundW(
        psz_sound: *const u16,
        hmod: *mut std::ffi::c_void,
        fdw_sound: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
fn play_via_cli(cue: SoundCue) {
    const SND_SYNC: u32 = 0x0000;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    let samples = synthesize(cue, 44_100);
    let wav = encode_wav_pcm16(&samples, 44_100);
    // PlaySoundW reads the WAV bytes through a 16-bit pointer; use an aligned buffer.
    let mut words = vec![0u16; wav.len().div_ceil(2)];
    unsafe {
        std::ptr::copy_nonoverlapping(
            wav.as_ptr(),
            words.as_mut_ptr().cast::<u8>(),
            wav.len(),
        );
        PlaySoundW(
            words.as_ptr(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(all(not(target_os = "linux"), not(target_os = "macos"), not(target_os = "windows")))]
fn play_via_cli(_cue: SoundCue) {}

fn sound_thread(rx: mpsc::Receiver<SoundCue>) {
    let mut engine: Option<AudioEngine> = None;
    while let Ok(cue) = rx.recv() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if engine.is_none() {
                engine = std::panic::catch_unwind(AudioEngine::new)
                    .ok()
                    .and_then(Result::ok);
            }
            if let Some(engine) = engine.as_ref() {
                engine.play(cue);
            } else {
                play_via_cli(cue);
            }
        }));
        if result.is_err() {
            engine = None;
        }
    }
}

fn sound_sender() -> &'static mpsc::Sender<SoundCue> {
    static SENDER: OnceLock<mpsc::Sender<SoundCue>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("tinyvoice-sound".into())
            .spawn(move || sound_thread(rx));
        tx
    })
}

/// Open the audio output device once at startup so the first cue is not delayed.
pub fn prewarm() {
    let _ = sound_sender();
}

/// Queue a subtle chime without blocking the caller. Never panics.
pub fn play(cue: SoundCue) {
    let _ = sound_sender().send(cue);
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
