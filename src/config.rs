use serde::{Deserialize, Serialize};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// The plan of the person, without a key.
    #[serde(rename = "chatgpt")]
    ChatGpt,
    // Plans used through their own program (`outside.rs`).
    ClaudeCode,
    Copilot,
    Kimi,
    Grok,
    Qwen,
    Mistral,
    OpenCode,
    OtherAgent,
    OpenRouter,
    OpenAI,
    Anthropic,
    Google,
    Ollama,
    Custom,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT (Plus, Pro)",
            Self::ClaudeCode => "Claude (Pro, Max)",
            Self::Copilot => "GitHub Copilot",
            Self::Kimi => "Kimi",
            Self::Grok => "Grok (SuperGrok)",
            Self::Qwen => "Qwen",
            Self::Mistral => "Mistral (Le Chat)",
            Self::OpenCode => "OpenCode (GLM, MiniMax…)",
            Self::OtherAgent => "Another program (ACP)",
            Self::OpenRouter => "OpenRouter",
            Self::OpenAI => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Google => "Google",
            Self::Ollama => "Ollama (local)",
            Self::Custom => "Custom API",
        }
    }

    /// Its name in the keyring and in the Settings page.
    pub fn id(self) -> &'static str {
        match self {
            Self::ChatGpt => crate::chatgpt::SLOT,
            Self::ClaudeCode => "claude_code",
            Self::Copilot => "copilot",
            Self::Kimi => "kimi",
            Self::Grok => "grok",
            Self::Qwen => "qwen",
            Self::Mistral => "mistral",
            Self::OpenCode => "open_code",
            Self::OtherAgent => "other_agent",
            Self::OpenRouter => "open_router",
            Self::OpenAI => "open_ai",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::Ollama => "ollama",
            Self::Custom => "custom",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::all().iter().copied().find(|p| p.id() == id)
    }

    pub fn env_key_name(self) -> Option<&'static str> {
        match self {
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::OpenAI => Some("OPENAI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Google => Some("GEMINI_API_KEY"),
            Self::Custom => Some("SKYDIVE_API_KEY"),
            _ => None,
        }
    }

    /// Paid by the month, not by a key.
    pub fn is_plan(self) -> bool {
        self == Self::ChatGpt || self.is_program()
    }

    /// Used through a program of its own.
    pub fn is_program(self) -> bool {
        use Provider::*;
        matches!(self, ClaudeCode | Copilot | Kimi | Grok | Qwen | Mistral | OpenCode | OtherAgent)
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chatgpt" => Some(Self::ChatGpt),
            "openrouter" => Some(Self::OpenRouter),
            "openai" => Some(Self::OpenAI),
            "anthropic" | "claude" => Some(Self::Anthropic),
            "google" | "gemini" => Some(Self::Google),
            "ollama" | "local" => Some(Self::Ollama),
            "custom" => Some(Self::Custom),
            other => Self::from_id(other),
        }
    }

    pub fn all() -> &'static [Provider] {
        &[
            Self::ChatGpt,
            Self::ClaudeCode,
            Self::Copilot,
            Self::Kimi,
            Self::Grok,
            Self::Qwen,
            Self::Mistral,
            Self::OpenCode,
            Self::OtherAgent,
            Self::OpenRouter,
            Self::OpenAI,
            Self::Anthropic,
            Self::Google,
            Self::Ollama,
            Self::Custom,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    Act,
    Guide,
    DryRun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyMode {
    AskRisky,
    AskEveryStep,
    Autonomous,
}

/// How fast it clicks and types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pace {
    Deliberate,
    Balanced,
    Fast,
}

impl Pace {
    /// Before each step, so that it can be followed.
    pub fn pause(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Self::Deliberate => 700,
            // As long as the arrow takes to get there.
            Self::Balanced => 220,
            Self::Fast => 0,
        })
    }
}

/// What is asked about before it is done, each chosen by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    Send,
    Pay,
    Delete,
    Trash,
    Close,
    Copy,
    System,
    Passwords,
}

impl Ask {
    pub const ALL: [Self; 8] = [Self::Send, Self::Pay, Self::Delete, Self::Trash, Self::Close, Self::Copy, Self::System, Self::Passwords];
    pub const DEFAULT: [Self; 6] = [Self::Send, Self::Pay, Self::Delete, Self::Trash, Self::System, Self::Passwords];

    /// The person said it with their own mouth, which anybody near can do too: what cannot be undone takes a click.
    pub fn by_voice(self) -> ByVoice {
        match self {
            Self::Send => ByVoice::ToSend,
            Self::Pay => ByVoice::WithName,
            Self::Delete | Self::System | Self::Passwords => ByVoice::No,
            Self::Trash | Self::Close | Self::Copy => ByVoice::Yes,
        }
    }
}

/// Whether a question may be answered yes by voice, the strictest last. No always may.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ByVoice {
    Yes,
    /// With the name, and "send it" is a yes.
    ToSend,
    WithName,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceInputMode {
    LocalWhisper,
    DirectAudio,
}

pub struct ModelPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub provider: Provider,
    pub supports_audio: bool,
}

/// Of a provider with a key, when none was chosen.
pub const DEFAULT_MODEL: &str = "openai/gpt-6-luna";

const fn preset(id: &'static str, label: &'static str, provider: Provider, supports_audio: bool) -> ModelPreset {
    ModelPreset { id, label, provider, supports_audio }
}

pub const PRESET_MODELS: &[ModelPreset] = &[
    preset("openai/gpt-6-luna", "GPT-6 Luna · Fast", Provider::OpenRouter, false),
    preset("openai/gpt-6.2-sol", "GPT-6.2 Sol · Strong", Provider::OpenRouter, false),
    preset("openai/gpt-6.3-astra", "GPT-6.3 Astra · Voice + Vision", Provider::OpenRouter, true),
    preset("anthropic/claude-haiku-5.5", "Claude Haiku 5.5 · Fast", Provider::OpenRouter, false),
    preset("anthropic/claude-sonnet-5.6", "Claude Sonnet 5.6 · Strong", Provider::OpenRouter, false),
    preset("google/gemini-3.8-flash", "Gemini 3.8 Flash · Voice + Vision", Provider::OpenRouter, true),
    preset("qwen/qwen3.8-omni-flash", "Qwen 3.8 Omni Flash · Voice + Vision", Provider::OpenRouter, true),
    // Until the account says which ones it has.
    preset("gpt-6-luna", "GPT-6 Luna · Fast", Provider::ChatGpt, false),
    preset("gpt-6.2-sol", "GPT-6.2 Sol · Strong", Provider::ChatGpt, false),
    preset("sonnet", "Claude Sonnet · Balanced", Provider::ClaudeCode, false),
    preset("haiku", "Claude Haiku · Fast", Provider::ClaudeCode, false),
    preset("opus", "Claude Opus · Strongest", Provider::ClaudeCode, false),
    preset("gpt-6-luna", "GPT-6 Luna · Fast", Provider::OpenAI, false),
    preset("gpt-6.2-sol", "GPT-6.2 Sol · Strong", Provider::OpenAI, false),
    preset("claude-haiku-5-5", "Claude Haiku 5.5 · Fast", Provider::Anthropic, false),
    preset("claude-sonnet-5-6", "Claude Sonnet 5.6 · Strong", Provider::Anthropic, false),
    preset("claude-opus-5-6", "Claude Opus 5.6 · Strongest", Provider::Anthropic, false),
    preset("gemini-3.8-flash", "Gemini 3.8 Flash · Voice + Vision", Provider::Google, true),
    preset("llama3.2-vision", "Ollama local · Vision", Provider::Ollama, false),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub provider: Provider,
    pub model: String,
    pub api_base: String,
    /// How "another program" is started.
    pub agent_command: String,
    pub api_key_override: Option<String>,
    pub mode: AgentMode,
    pub safety: SafetyMode,
    pub asks_before: Vec<Ask>,
    /// Texts are put in at once, not typed.
    pub paste: bool,
    pub voice_input: VoiceInputMode,
    pub voice_reply: bool,
    /// The microphone stays open after a request, until it is closed or nothing was said for this many seconds. 0 is no limit.
    pub follow_up: bool,
    pub follow_up_seconds: u64,
    /// Called, it opens to write rather than to listen.
    pub opens_typing: bool,
    pub pace: Pace,
    /// What the person wants it to know each time.
    pub instructions: String,
    pub lower_sound: bool,
    pub keep_voice: bool,
    /// Names the recognizer gets wrong.
    pub words: String,
    /// Listens for its name while nothing is asked.
    pub wake: bool,
    pub wake_names: String,
    pub max_steps: usize,
    /// Where a decision model answers, as `http://localhost:8899`. Empty is without one.
    pub decision_base: String,
    /// Its name, for a server that has several.
    pub decision_model: String,
    pub portal_restore_token: Option<String>,
    /// "system", "light" or "dark".
    pub theme: String,
    pub show_marks: bool,
    pub global_shortcut: String,
}

pub const NAMES: &str = "Skydive, Hey Skydive";

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: Provider::ClaudeCode,
            model: "sonnet".into(),
            api_base: String::new(),
            agent_command: String::new(),
            api_key_override: None,
            mode: AgentMode::Act,
            safety: SafetyMode::AskRisky,
            asks_before: Ask::DEFAULT.to_vec(),
            paste: false,
            voice_input: VoiceInputMode::LocalWhisper,
            voice_reply: false,
            follow_up: true,
            follow_up_seconds: 30,
            opens_typing: false,
            pace: Pace::Balanced,
            instructions: String::new(),
            lower_sound: true,
            keep_voice: false,
            words: String::new(),
            wake: false,
            wake_names: NAMES.into(),
            max_steps: 25,
            decision_base: String::new(),
            decision_model: String::new(),
            portal_restore_token: None,
            theme: "system".into(),
            show_marks: true,
            global_shortcut: "CTRL+ALT+space".into(),
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            PathBuf::from(xdg).join("skydive-linux/config.toml")
        } else {
            let home = std::env::var_os("HOME").unwrap_or_else(|| ".".into());
            PathBuf::from(home).join(".config/skydive-linux/config.toml")
        }
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let mut cfg = match fs::read_to_string(&path).map(|raw| toml::from_str::<Config>(&raw)) {
            Ok(Ok(cfg)) => cfg,
            Ok(Err(e)) => {
                // What was chosen about asking would be gone at the next save without a word: it is put aside.
                let aside = path.with_extension("toml.broken");
                eprintln!("{} cannot be read, so the defaults are used. It is kept as {}.\n{e}", path.display(), aside.display());
                let _ = fs::rename(&path, &aside);
                Self::default()
            }
            Err(_) => Self::default(),
        };
        cfg.apply_env_overrides();
        if cfg.max_steps == 0 || cfg.max_steps > 100 {
            cfg.max_steps = 25;
        }
        // "Do not ask" is now nothing in the list.
        if cfg.safety == SafetyMode::Autonomous {
            cfg.safety = SafetyMode::AskRisky;
            cfg.asks_before.clear();
        }
        cfg.follow_up_seconds = cfg.follow_up_seconds.min(3600);
        // Left empty, a program takes its own.
        if cfg.model.trim().is_empty() && !cfg.provider.is_program() {
            cfg.model = DEFAULT_MODEL.into();
        }
        cfg
    }

    pub fn apply_env_overrides(&mut self) {
        if let Ok(p) = std::env::var("SKYDIVE_PROVIDER") {
            if let Some(prov) = Provider::from_str_loose(&p) {
                self.provider = prov;
            }
        }
        if let Ok(m) = std::env::var("SKYDIVE_MODEL") {
            let m = m.trim();
            if !m.is_empty() {
                self.model = m.to_owned();
            }
        }
        if let Ok(base) = std::env::var("SKYDIVE_API_BASE") {
            let base = base.trim();
            if !base.is_empty() {
                self.api_base = base.to_owned();
            }
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.wake_names.split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect()
    }

    /// Its name is one of the words the recognizer would write wrong.
    pub fn expected_words(&self) -> String {
        [self.wake_names.trim(), self.words.trim()].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(", ")
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Could not create the settings folder: {e}"))?;
        }
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| format!("Could not encode the settings: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        // It may hold a key: nobody else reads it, not even while it is being written.
        let _ = fs::remove_file(&tmp);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut file| file.write_all(encoded.as_bytes()))
            .map_err(|e| format!("Could not write the settings: {e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("Could not save the settings: {e}"))?;
        Ok(())
    }

    pub fn resolve_api_key(&self) -> Option<String> {
        if self.provider.is_plan() {
            return None;
        }
        if let Some(k) = &self.api_key_override {
            let t = k.trim();
            if !t.is_empty() {
                return Some(t.to_owned());
            }
        }
        if let Some(key) = crate::secrets::cached(self.provider.id()) {
            return Some(key);
        }
        if let Some(env_name) = self.provider.env_key_name() {
            if let Ok(v) = std::env::var(env_name) {
                let t = v.trim();
                if !t.is_empty() {
                    return Some(t.to_owned());
                }
            }
        }
        None
    }

    /// The name the provider itself knows: "openai/gpt-6-luna" is how OpenRouter calls it.
    pub fn wire_model(&self) -> String {
        let vendor = match self.provider {
            Provider::ChatGpt | Provider::OpenAI => "openai/",
            Provider::Anthropic => "anthropic/",
            Provider::Google => "google/",
            _ => return self.model.clone(),
        };
        let name = self.model.trim_start_matches(vendor);
        if self.provider == Provider::Anthropic { name.replace('.', "-") } else { name.to_owned() }
    }

    pub fn effective_api_base(&self) -> String {
        let custom = self.api_base.trim().trim_end_matches('/');
        if !custom.is_empty() {
            return custom.to_owned();
        }
        match self.provider {
            Provider::OpenRouter => "https://openrouter.ai/api/v1".into(),
            Provider::ChatGpt | Provider::OpenAI => "https://api.openai.com/v1".into(),
            Provider::Anthropic => "https://api.anthropic.com".into(),
            Provider::Google => "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            Provider::Ollama => "http://127.0.0.1:11434/v1".into(),
            Provider::Custom => "http://127.0.0.1:8000/v1".into(),
            _ => String::new(),
        }
    }

    /// Whether a request can be sent as it is set now.
    pub fn is_ready(&self) -> bool {
        match self.provider {
            Provider::ChatGpt => crate::chatgpt::who().0,
            Provider::Ollama | Provider::Custom => true,
            p if p.is_program() => crate::outside::is_installed(self),
            _ => self.resolve_api_key().is_some(),
        }
    }

    pub fn model_supports_audio(&self) -> bool {
        if self.provider.is_plan() {
            return false;
        }
        let m = self.model.to_ascii_lowercase();
        if PRESET_MODELS
            .iter()
            .any(|p| p.id.eq_ignore_ascii_case(&self.model) && p.supports_audio)
        {
            return true;
        }
        m.contains("omni")
            || m.contains("gpt-audio")
            || m.contains("gpt-6.3-astra")
            || m.contains("gpt-astra-latest")
            || m.contains("gemini-3")
            || m.contains("gemini-4")
            || m.contains("gemini-2.5")
    }

    pub fn short_model_name(&self) -> String {
        if let Some(p) = PRESET_MODELS.iter().find(|p| p.id == self.model) {
            return p.label.split(" · ").next().unwrap_or(p.label).to_owned();
        }
        if self.model.is_empty() {
            return self.provider.label().split(" (").next().unwrap_or("").to_owned();
        }
        self.model
            .rsplit('/')
            .next()
            .unwrap_or(&self.model)
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_ask_and_use_the_plan() {
        let cfg = Config::default();
        assert_eq!(cfg.provider, Provider::ClaudeCode);
        assert!(PRESET_MODELS.iter().any(|m| m.provider == cfg.provider && m.id == cfg.model));
        assert_eq!(cfg.mode, AgentMode::Act);
        assert_eq!(cfg.safety, SafetyMode::AskRisky);
        assert!(cfg.asks_before.contains(&Ask::System));
    }

    #[test]
    fn each_provider_gets_its_own_name() {
        let named = |provider, model: &str| Config { provider, model: model.into(), ..Config::default() }.wire_model();
        assert_eq!(named(Provider::OpenRouter, "openai/gpt-6-luna"), "openai/gpt-6-luna");
        assert_eq!(named(Provider::OpenAI, "openai/gpt-6-luna"), "gpt-6-luna");
        assert_eq!(named(Provider::Anthropic, "anthropic/claude-haiku-5.5"), "claude-haiku-5-5");
        assert_eq!(named(Provider::Custom, "a/b.c"), "a/b.c");
        for provider in Provider::all().iter().filter(|p| **p != Provider::Custom && (!p.is_program() || **p == Provider::ClaudeCode)) {
            assert!(PRESET_MODELS.iter().any(|m| m.provider == *provider), "{provider:?}");
        }
        for provider in Provider::all() {
            assert_eq!(Provider::from_id(provider.id()), Some(*provider));
            let cfg = Config { provider: *provider, ..Config::default() };
            assert_eq!(crate::outside::program(&cfg).is_some(), provider.is_program(), "{provider:?}");
            assert_eq!(toml::from_str::<Config>(&toml::to_string(&cfg).unwrap()).unwrap().provider, *provider);
        }
    }

    #[test]
    fn toml_round_trip() {
        let mut cfg = Config { provider: Provider::OpenRouter, ..Config::default() };
        cfg.model = "google/gemini-3.8-flash".into();
        cfg.voice_input = VoiceInputMode::DirectAudio;
        cfg.voice_reply = true;
        cfg.portal_restore_token = Some("tok-123".into());
        assert!(cfg.model_supports_audio());
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.model, "google/gemini-3.8-flash");
        assert_eq!(parsed.voice_input, VoiceInputMode::DirectAudio);
        assert_eq!(parsed.portal_restore_token.as_deref(), Some("tok-123"));
        assert!(parsed.voice_reply);
    }

    #[test]
    fn audio_capability_detection() {
        let mut cfg = Config { provider: Provider::OpenRouter, model: DEFAULT_MODEL.into(), ..Config::default() };
        assert!(!cfg.model_supports_audio());
        cfg.model = "openai/gpt-6.3-astra".into();
        assert!(cfg.model_supports_audio());
        cfg.model = "qwen/qwen3.8-omni-flash".into();
        assert!(cfg.model_supports_audio());
        cfg.model = "anthropic/claude-sonnet-5.5".into();
        assert!(!cfg.model_supports_audio());
    }
}
