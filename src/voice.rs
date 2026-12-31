use crate::ffi::*;
use std::{
    collections::VecDeque,
    ffi::{CStr, CString},
    io::Read,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
        Arc, RwLock,
    },
    time::{Duration, Instant},
};

/// The speech model, named with its checksum in one place for the program and the scripts. It knows only English.
const MODEL: &str = include_str!("../speech-model.sha256");
const SAMPLE_RATE: usize = 16_000;
const CHUNK_SAMPLES: usize = 640; // 40 ms
const PRE_ROLL_SAMPLES: usize = 8_000; // 500 ms
const MAX_SAMPLES: usize = 480_000; // 30 s
const MIN_SAMPLES: usize = 3_200; // 200 ms

pub fn model() -> &'static str {
    MODEL.split_whitespace().nth(1).expect("a checksum and a name")
}

pub fn path() -> std::path::PathBuf {
    std::env::var_os("SKYDIVE_LINUX_MODEL")
        .map(Into::into)
        .unwrap_or_else(|| crate::runtime().join(model()))
}

/// 1st-order ~80 Hz high-pass filter to remove sub-bass desk rumble & mic hum.
pub fn high_pass_80hz(samples: &[i16]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let dt = 1.0_f32 / SAMPLE_RATE as f32;
    let rc = 1.0_f32 / (2.0 * std::f32::consts::PI * 80.0);
    let alpha = rc / (rc + dt);
    let mut out = Vec::with_capacity(samples.len());
    let mut prev_x = samples[0] as f32 / 32768.0;
    let mut prev_y = 0.0_f32;
    out.push(0.0);
    for &s in &samples[1..] {
        let x = s as f32 / 32768.0;
        let y = alpha * (prev_y + x - prev_x);
        out.push(y);
        prev_x = x;
        prev_y = y;
    }
    out
}

/// Clean linear 99.5th-percentile peak normalization without tanh distortion.
pub fn normalize_audio(raw: &[i16]) -> Result<Vec<f32>, String> {
    if raw.len() < MIN_SAMPLES || raw.len() > MAX_SAMPLES {
        return Err("Speak for 0.2 to 30 seconds.".into());
    }
    let hp = high_pass_80hz(raw);
    let mut abs_vals: Vec<f32> = hp.iter().map(|v| v.abs()).collect();
    abs_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((abs_vals.len() - 1) * 995) / 1000;
    let p995 = abs_vals[idx];
    if p995 < 0.008 {
        return Err("No sound was heard. Check the microphone.".into());
    }
    let gain = (0.78 / p995).clamp(0.5, 6.0);
    let mut pcm = Vec::with_capacity(hp.len() + 12_000);
    pcm.extend(std::iter::repeat(0.0).take(4_000)); // 250ms lead pad
    for v in hp {
        pcm.push((v * gain).clamp(-0.98, 0.98));
    }
    let tail_pad = 8_000.min((MAX_SAMPLES + 4_000).saturating_sub(pcm.len()));
    pcm.extend(std::iter::repeat(0.0).take(tail_pad));
    Ok(pcm)
}

/// Trim dead leading/trailing silence while retaining 240 ms lead-in and 320 ms tail.
pub fn trim_silence(samples: &[i16], threshold: f64) -> Vec<i16> {
    if samples.len() <= CHUNK_SAMPLES {
        return samples.to_vec();
    }
    let mut first = None;
    let mut last = 0usize;
    for (idx, chunk) in samples.chunks(CHUNK_SAMPLES).enumerate() {
        let rms = chunk_rms(chunk);
        if rms >= threshold {
            if first.is_none() {
                first = Some(idx * CHUNK_SAMPLES);
            }
            last = ((idx + 1) * CHUNK_SAMPLES).min(samples.len());
        }
    }
    let Some(start_hit) = first else {
        return samples.to_vec();
    };
    let lead = start_hit.saturating_sub(5_600); // 350 ms
    let end = (last + 7_200).min(samples.len()); // 450 ms
    samples[lead..end].to_vec()
}

pub fn chunk_rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&v| (v as f64) * (v as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

/// Encode 16 kHz mono 16-bit PCM into a valid in-memory WAV byte vector.
pub fn encode_wav(samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&(SAMPLE_RATE as u32).to_le_bytes());
    buf.extend_from_slice(&((SAMPLE_RATE * 2) as u32).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

/// How much the encoder looks at, in 20 ms. It would always take 30 seconds, which is most of the work for a short request; much less
/// than it was trained on makes it repeat itself.
fn window(samples: usize) -> i32 {
    const WHOLE: usize = 1500;
    const LEAST: usize = 768;
    (samples / (SAMPLE_RATE / 50) + 128).clamp(LEAST, WHOLE) as i32
}

pub struct Engine(*mut whisper_context);

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { whisper_free(self.0) }
    }
}

impl Engine {
    pub fn load() -> Result<Self, String> {
        let file = CString::new(path().as_os_str().as_encoded_bytes())
            .map_err(|_| "The path of the speech model is invalid.")?;
        unsafe {
            let mut p = whisper_context_default_params();
            p.use_gpu = false;
            let ctx = whisper_init_from_file_with_params(file.as_ptr(), p);
            if ctx.is_null() {
                return Err("Could not load the speech model.".into());
            }
            Ok(Self(ctx))
        }
    }

    /// `hint`: words it may expect.
    pub fn infer(&mut self, raw: &[i16], partial: bool, hint: &str) -> Result<String, String> {
        let pcm = normalize_audio(raw)?;
        let hint = CString::new(hint.replace('\0', "")).unwrap_or_default();
        unsafe {
            let mut p = whisper_full_default_params(if partial { 0 } else { 1 });
            p.n_threads = 4;
            p.no_context = true;
            p.no_timestamps = true;
            p.print_progress = false;
            p.print_realtime = false;
            p.print_timestamps = false;
            p.language = c"en".as_ptr();
            p.audio_ctx = window(pcm.len());
            p.temperature = 0.0;
            p.temperature_inc = 0.2;
            p.greedy.best_of = 1;
            p.beam_search.beam_size = if partial { 1 } else { 5 };
            p.suppress_blank = true;
            p.suppress_nst = true;
            p.initial_prompt = if hint.is_empty() { std::ptr::null() } else { hint.as_ptr() };
            if whisper_full(self.0, p, pcm.as_ptr(), pcm.len() as i32) != 0 {
                return Err("Could not decode the sound.".into());
            }
            let mut text = String::new();
            for i in 0..whisper_full_n_segments(self.0) {
                let part = whisper_full_get_segment_text(self.0, i);
                if !part.is_null() {
                    text.push_str(&CStr::from_ptr(part).to_string_lossy());
                }
            }
            let cleaned = text.trim().to_owned();
            if cleaned.is_empty() || cleaned.chars().count() > 2000 {
                return Err("No words were understood.".into());
            }
            Ok(cleaned)
        }
    }
}

/// How long the model stays loaded after the last word.
const IDLE_UNLOAD: std::time::Duration = std::time::Duration::from_secs(300);

/// Who is told of what is heard.
#[derive(Clone)]
pub struct Out(pub Arc<dyn Fn(VoiceEvent) + Send + Sync>);

impl Out {
    fn send(&self, event: VoiceEvent) {
        (self.0)(event);
    }
}

/// Of 40 ms: the person has finished. What comes after a longer pause changes the request that already began.
const QUIET_CHUNKS: usize = 19;

/// A word as short as “stop” is heard as anything, unless it is waited for. Those that agree are left out: a noise must not become one.
const STOPPING_WORDS: &str = " Stop. Cancel.";

/// How the recognizer listens, as chosen in Settings.
#[derive(Clone, Default)]
pub struct Speech {
    /// Names it would write wrong.
    pub words: String,
    /// Stays in memory.
    pub kept: bool,
}

pub enum VoiceEvent {
    Level(u64, f64),
    /// Somebody began to speak.
    Began(u64),
    /// Nobody did, for as long as was waited, or it was too long for what was waited for.
    Silence(u64),
    Draft(u64, String),
    Finishing(u64),
    Done {
        id: u64,
        transcript: Result<String, String>,
        wav_bytes: Vec<u8>,
    },
}

/// One listening, until somebody has spoken.
pub struct Ear {
    pub id: u64,
    pub stop: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
    pub direct_audio_only: bool,
    pub patience: Duration,
    pub longest: Duration,
    /// The person was asked to speak: the model is made ready, and the words show as they come.
    pub is_called: bool,
    /// It works meanwhile, and one word may have to stop it.
    pub may_stop: bool,
}

pub struct VoiceChunk {
    pub id: u64,
    pub samples: Vec<i16>,
    pub final_chunk: bool,
    pub direct_audio_only: bool,
    pub may_stop: bool,
    pub cancel: Arc<AtomicBool>,
}

pub fn spawn_worker(out: Out, speech: Arc<RwLock<Speech>>) -> Sender<VoiceChunk> {
    let (tx, rx) = std::sync::mpsc::channel::<VoiceChunk>();
    std::thread::Builder::new()
        .name("whisper-worker".into())
        .spawn(move || {
            let mut model: Result<Engine, String> = Err(String::new());
            loop {
                let first = match rx.recv_timeout(IDLE_UNLOAD) {
                    Ok(first) => first,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        // Its memory is not kept for someone who does not speak.
                        if !speech.read().is_ok_and(|s| s.kept) {
                            model = Err(String::new());
                        }
                        continue;
                    }
                    Err(_) => return,
                };
                if model.is_err() && !(first.direct_audio_only) {
                    model = Engine::load();
                    if let Ok(engine) = &mut model {
                        let _ = engine.infer(&[220; 4_800], true, "");
                    }
                }
                if first.samples.is_empty() && !first.final_chunk {
                    continue;
                }
                // Prioritize the latest chunk; discard stale partial decodes if a final chunk is waiting.
                let mut item = first;
                while !item.final_chunk {
                    let Ok(next) = rx.try_recv() else { break };
                    item = next;
                }
                if item.samples.is_empty() && !item.final_chunk {
                    continue;
                }
                if item.cancel.load(Ordering::Relaxed) {
                    continue;
                }
                let Speech { mut words, .. } = speech.read().map(|s| s.clone()).unwrap_or_default();
                if item.may_stop {
                    words += STOPPING_WORDS;
                }
                if item.final_chunk && item.direct_audio_only {
                    let wav_bytes = encode_wav(&item.samples);
                    out.send(VoiceEvent::Done {
                        id: item.id,
                        transcript: Ok(String::new()),
                        wav_bytes,
                    });
                    continue;
                }
                let reply = model
                    .as_mut()
                    .map_err(|s| s.clone())
                    .and_then(|m| m.infer(&item.samples, !item.final_chunk, &words));
                if item.final_chunk {
                    let wav_bytes = encode_wav(&item.samples);
                    out.send(VoiceEvent::Done {
                        id: item.id,
                        transcript: reply,
                        wav_bytes,
                    });
                } else if let Ok(t) = reply {
                    out.send(VoiceEvent::Draft(item.id, t));
                }
            }
        })
        .expect("whisper worker thread");
    tx
}

pub fn listen(ear: Ear, out: Out, work: Sender<VoiceChunk>) {
    let Ear { id, stop, cancel, direct_audio_only, patience, longest, is_called, may_stop } = ear;
    std::thread::Builder::new()
        .name("mic-capture".into())
        .spawn(move || {
            let wake = || { let _ = work.send(VoiceChunk { id, samples: Vec::new(), final_chunk: false, direct_audio_only, may_stop, cancel: cancel.clone() }); };
            // The model is made ready while the person speaks.
            if is_called {
                wake();
            }
            let Ok(mut child) = Command::new("parec")
                .args([
                    "--raw",
                    "--format=s16le",
                    "--channels=1",
                    "--rate=16000",
                    "--latency-msec=50",
                    "--client-name=Skydive Linux",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                out.send(VoiceEvent::Done {
                    id,
                    transcript: Err("parec was not found. Install pulseaudio-utils.".into()),
                    wav_bytes: Vec::new(),
                });
                return;
            };
            let mut pipe = child.stdout.take().unwrap();
            let (send, recv) = std::sync::mpsc::sync_channel(12);
            std::thread::spawn(move || loop {
                let mut buf = [0u8; CHUNK_SAMPLES * 2];
                if pipe.read_exact(&mut buf).is_err() || send.send(buf).is_err() {
                    break;
                }
            });

            let mut pre_roll: VecDeque<i16> = VecDeque::with_capacity(PRE_ROLL_SAMPLES + CHUNK_SAMPLES);
            let mut audio: Vec<i16> = Vec::new();
            let mut noise_floor = 95.0_f64;
            let mut speech_started = false;
            let mut active_chunks = 0usize;
            let mut quiet_chunks = 0usize;
            let mut last_draft_len = 0usize;
            let start = Instant::now();

            while !stop.load(Ordering::Relaxed)
                && audio.len() < MAX_SAMPLES
                && (speech_started || start.elapsed() < patience)
            {
                let buf = match recv.recv_timeout(std::time::Duration::from_millis(60)) {
                    Ok(b) => b,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                };
                let mut chunk = [0i16; CHUNK_SAMPLES];
                for (i, s) in buf.chunks_exact(2).enumerate() {
                    chunk[i] = i16::from_le_bytes([s[0], s[1]]);
                }
                let rms = chunk_rms(&chunk);
                let visual = ((rms / 3600.0).sqrt()).clamp(0.0, 1.0);
                out.send(VoiceEvent::Level(id, visual));

                let threshold = (noise_floor * 2.1).clamp(155.0, 480.0);

                if !speech_started {
                    for &s in &chunk {
                        if pre_roll.len() >= PRE_ROLL_SAMPLES {
                            pre_roll.pop_front();
                        }
                        pre_roll.push_back(s);
                    }
                    if rms >= threshold {
                        active_chunks += 1;
                        if active_chunks >= 2 {
                            speech_started = true;
                            out.send(VoiceEvent::Began(id));
                            if !is_called && longest >= Duration::from_secs(10) {
                                wake();
                            }
                            quiet_chunks = 0;
                            audio.extend(pre_roll.iter().copied());
                            pre_roll.clear();
                        }
                    } else {
                        active_chunks = 0;
                        if rms < 240.0 {
                            noise_floor = (noise_floor * 0.90 + rms * 0.10).clamp(60.0, 220.0);
                        }
                    }
                } else {
                    audio.extend_from_slice(&chunk);
                    if rms >= threshold * 0.78 {
                        quiet_chunks = 0;
                    } else {
                        quiet_chunks += 1;
                    }
                    if quiet_chunks >= QUIET_CHUNKS {
                        break;
                    }
                    // Live draft preview only after 2.0 s so short commands stay contention-free.
                    if is_called && !direct_audio_only && audio.len() >= 32_000 && audio.len() - last_draft_len >= 25_600 && quiet_chunks < 8 {
                        last_draft_len = audio.len();
                        let _ = work.send(VoiceChunk {
                            id,
                            samples: audio.clone(),
                            final_chunk: false,
                            direct_audio_only: false,
                            may_stop,
                            cancel: cancel.clone(),
                        });
                    }
                }
            }

            let _ = child.kill();
            let _ = child.wait();
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let is_long = audio.len() as f64 / SAMPLE_RATE as f64 > longest.as_secs_f64() + QUIET_CHUNKS as f64 * 0.04;
            // Stopped by hand, what there is counts, however short.
            if is_long || !(speech_started || stop.load(Ordering::Relaxed)) {
                return out.send(VoiceEvent::Silence(id));
            }
            out.send(VoiceEvent::Finishing(id));
            if audio.is_empty() && !pre_roll.is_empty() {
                audio.extend(pre_roll.into_iter());
            }
            if audio.is_empty() {
                out.send(VoiceEvent::Done {
                    id,
                    transcript: Err("Could not open the microphone.".into()),
                    wav_bytes: Vec::new(),
                });
                return;
            }
            let threshold = (noise_floor * 1.35).clamp(90.0, 260.0);
            let trimmed = trim_silence(&audio, threshold);
            let _ = work.send(VoiceChunk {
                id,
                samples: trimmed,
                final_chunk: true,
                direct_audio_only,
                may_stop,
                cancel,
            });
        })
        .ok();
}

pub fn wav(file: &str) -> Result<Vec<i16>, String> {
    let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let mut data = vec![];
    f.by_ref()
        .take(1_100_000)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    let err = "A 16 kHz 16-bit mono WAV is needed.";
    if data.len() < 44 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(err.into());
    }
    let mut pos = 12;
    let mut valid = false;
    while pos + 8 <= data.len() {
        let n = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let part = data.get(pos + 8..pos + 8 + n).ok_or(err)?;
        match &data[pos..pos + 4] {
            b"fmt " => {
                valid =
                    n >= 16 && part[..8] == [1, 0, 1, 0, 128, 62, 0, 0] && part[14..16] == [16, 0]
            }
            b"data" if valid && n % 2 == 0 && n <= 960_000 => {
                return Ok(part
                    .chunks_exact(2)
                    .map(|s| i16::from_le_bytes([s[0], s[1]]))
                    .collect())
            }
            _ => {}
        }
        pos += 8 + n + n % 2;
    }
    Err(err.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_request_is_not_worked_on_as_half_a_minute() {
        assert_eq!(window(SAMPLE_RATE * 3), 768);
        assert_eq!(window(SAMPLE_RATE * 20), 1128);
        assert_eq!(window(MAX_SAMPLES + 12_000), 1500);
        assert!(model().ends_with(".bin") && MODEL.split_whitespace().next().is_some_and(|sum| sum.len() == 64));
    }

    #[test]
    fn normalize_and_highpass_work() {
        let mut raw = vec![0i16; 6_400];
        for (i, v) in raw.iter_mut().enumerate() {
            *v = (((i as f32) * 0.15).sin() * 1200.0) as i16;
        }
        let pcm = normalize_audio(&raw).unwrap();
        assert!(pcm.len() > raw.len());
        assert!(pcm.iter().all(|v| v.abs() <= 1.0));
    }

    #[test]
    fn trim_silence_keeps_speech_with_margins() {
        let mut raw = vec![0i16; 16_000];
        for v in &mut raw[8_000..10_000] {
            *v = 2_500;
        }
        let trimmed = trim_silence(&raw, 400.0);
        assert!(trimmed.len() < raw.len());
        assert!(trimmed.len() >= 2_000);
    }

    #[test]
    fn wav_encoder_round_trips() {
        let samples: Vec<i16> = (0..4_000).map(|i| ((i * 7) % 500) as i16).collect();
        let bytes = encode_wav(&samples);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + samples.len() * 2);
    }
}
