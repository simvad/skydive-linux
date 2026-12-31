//! Non-blocking TTS player preferring local Piper ONNX voices, falling back to spd-say.

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

#[derive(Clone, Default)]
pub struct TtsPlayer {
    active: Arc<Mutex<Vec<Child>>>,
    /// Asked to speak, and not heard yet.
    starting: Arc<AtomicBool>,
    /// The voice is that of a service, which goes on by itself.
    is_service: Arc<AtomicBool>,
}

struct Started(Arc<AtomicBool>);

impl Drop for Started {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl TtsPlayer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        if let Ok(mut list) = self.active.lock() {
            list.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
            for child in list.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if self.is_service.swap(false, Ordering::Relaxed) && !list.is_empty() {
                let _ = Command::new("spd-say").arg("--cancel").status();
            }
            list.clear();
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.starting.load(Ordering::Relaxed) || self.active.lock().is_ok_and(|mut list| list.iter_mut().any(|c| matches!(c.try_wait(), Ok(None))))
    }

    pub fn speak(&self, text: &str) {
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return;
        }
        self.stop();
        let msg = cleaned.chars().take(700).collect::<String>();
        let active = self.active.clone();
        let is_service = self.is_service.clone();
        self.starting.store(true, Ordering::Relaxed);
        let starting = Started(self.starting.clone());

        std::thread::Builder::new()
            .name("tts-player".into())
            .spawn(move || {
                let _starting = starting;
                if let Some((piper_bin, model_path)) = find_piper_voice() {
                    if let Ok(mut piper) = Command::new(piper_bin)
                        .args(["--model"])
                        .arg(model_path)
                        .args(["--output_raw"])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        if let Some(mut sin) = piper.stdin.take() {
                            use std::io::Write;
                            let _ = sin.write_all(msg.as_bytes());
                        }
                        if let Some(sout) = piper.stdout.take() {
                            let player_bin = if glib::find_program_in_path("pw-play").is_some() {
                                ("pw-play", vec!["--raw", "--format=s16", "--rate=22050", "--channels=1", "-"])
                            } else {
                                ("paplay", vec!["--raw", "--format=s16le", "--rate=22050", "--channels=1"])
                            };
                            if let Ok(player) = Command::new(player_bin.0)
                                .args(player_bin.1)
                                .stdin(sout)
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .spawn()
                            {
                                if let Ok(mut list) = active.lock() {
                                    list.push(piper);
                                    list.push(player);
                                }
                                return;
                            }
                        }
                        let _ = piper.kill();
                    }
                }
                if glib::find_program_in_path("spd-say").is_some() {
                    if let Ok(child) = Command::new("spd-say")
                        .args(["--wait", "-l", "en", "--", &msg])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        if let Ok(mut list) = active.lock() {
                            is_service.store(true, Ordering::Relaxed);
                            list.push(child);
                        }
                    }
                }
            })
            .ok();
    }
}

/// An English one, or else whichever there is.
fn find_piper_voice() -> Option<(PathBuf, PathBuf)> {
    let bin = glib::find_program_in_path("piper")?;
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join(".local/share/skydive-linux/voices");
    let entries = std::fs::read_dir(dir).ok()?;
    let mut fallback = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("onnx") {
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if fname.starts_with("en") || fname.contains("-en_") {
                return Some((bin, path));
            }
            if fallback.is_none() {
                fallback = Some(path);
            }
        }
    }
    fallback.map(|p| (bin, p))
}
