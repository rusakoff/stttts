use crate::profiles::ProfileId;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

const KEY_NAMES: &[&str] = &[
    "OPENCODE_GO_API_KEY",
    "OPENCODEGO_API_KEY",
    "OPENCODE_API_KEY",
    "OPENCODE_GO_KEY",
    "OPENCODE_KEY",
];
#[cfg(any(target_os = "macos", windows))]
const KEYCHAIN_SERVICE: &str = "ru.local.efir";
#[cfg(any(target_os = "macos", windows))]
const KEYCHAIN_ACCOUNT: &str = "OpenCode Go";

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TtsEngine {
    #[cfg_attr(not(any(target_os = "macos", windows)), default)]
    #[cfg_attr(
        not(target_os = "macos"),
        serde(alias = "f5-ru", alias = "audio8", alias = "qwen")
    )]
    Vosk,
    #[cfg_attr(target_os = "macos", default)]
    #[cfg_attr(
        target_os = "macos",
        serde(alias = "f5-ru", alias = "audio8", alias = "qwen")
    )]
    Silero,
    Piper,
    #[serde(rename = "tiny-voca-ru")]
    TinyVocaRu,
    #[serde(rename = "xvibe-pocket-tts")]
    XVibePocketTts,
    #[serde(rename = "kokoro-ru")]
    KokoroRu,
    #[serde(rename = "qwen-ru")]
    QwenRu,
    #[serde(rename = "zonos3-mini")]
    #[cfg_attr(windows, default)]
    Zonos3Mini,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub enum QwenSize {
    #[default]
    #[serde(rename = "1.7b")]
    Ru17,
    #[serde(rename = "0.6b")]
    Base06,
}

pub const QWEN_SUPPORTED: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));
pub const ZONOS_SUPPORTED: bool = cfg!(any(
    windows,
    all(target_os = "macos", target_arch = "aarch64")
));

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub enum TinyVocaRuVoice {
    #[default]
    #[serde(rename = "F")]
    Female,
    #[serde(rename = "M")]
    Male,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum XVibeVoice {
    #[default]
    MaleDeep,
    FemaleSilky,
    MaleAuthoritative,
    Profile(ProfileId),
}

impl XVibeVoice {
    pub fn key(self) -> String {
        match self {
            Self::MaleDeep => "male_deep".into(),
            Self::FemaleSilky => "female_silky".into(),
            Self::MaleAuthoritative => "male_authoritative".into(),
            Self::Profile(id) => id.key(),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum KokoroRuVoice {
    #[default]
    Sveta,
    Masha,
    Dima,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub enum SileroVersion {
    #[default]
    #[serde(rename = "5.6")]
    V56,
    #[serde(rename = "4.0")]
    V4,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SileroVoice {
    Host,
    Custom(uuid::Uuid),
    Klyukvin,
    Burunov,
    Chonishvili,
    Aidar,
    Baya,
    Kseniya,
    #[default]
    Xenia,
    Eugene,
}

impl SileroVoice {
    pub fn openvoice_profile(self) -> Option<ProfileId> {
        match self {
            Self::Host => Some(ProfileId::Recording),
            Self::Custom(id) => Some(ProfileId::Custom(id)),
            _ => None,
        }
    }

    pub fn is_rvc(self) -> bool {
        matches!(self, Self::Klyukvin | Self::Burunov | Self::Chonishvili)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenVoiceSource {
    #[default]
    Aidar,
    Eugene,
    Baya,
    Xenia,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RvcSource {
    #[default]
    Eugene,
    Aidar,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RvcEq {
    #[default]
    Flat,
    Warm,
    Clear,
    Both,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PitchRange {
    #[default]
    Normal,
    Wider,
    Wide,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RvcTuning {
    pub source: RvcSource,
    pub pitch: i8,
    pub range: PitchRange,
    pub eq: RvcEq,
    pub dynamics: bool,
    pub pauses: bool,
    pub breath: bool,
}

impl RvcTuning {
    pub const LIVELY: Self = Self {
        source: RvcSource::Aidar,
        pitch: -2,
        range: PitchRange::Wider,
        eq: RvcEq::Both,
        dynamics: true,
        pauses: true,
        breath: true,
    };
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Intonation {
    #[default]
    Neutral,
    Conversational,
    Expressive,
    Natural,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub model: String,
    pub quick_replies: bool,
    pub early_replies: bool,
    pub topic: String,
    pub prompt: String,
    pub voice: u8,
    pub tts_engine: TtsEngine,
    pub silero_version: SileroVersion,
    pub silero_stress: bool,
    pub silero_max_quality: bool,
    pub silero_smooth_eugene: bool,
    pub silero_intonation: Intonation,
    pub silero_voice: SileroVoice,
    pub openvoice_source: OpenVoiceSource,
    pub openvoice_intonation: Intonation,
    pub rvc_tuning: std::collections::BTreeMap<SileroVoice, RvcTuning>,
    pub tiny_voca_ru_voice: TinyVocaRuVoice,
    pub xvibe_voice: XVibeVoice,
    pub kokoro_ru_voice: KokoroRuVoice,
    pub qwen_ru_profile: ProfileId,
    pub qwen_size: QwenSize,
    pub zonos_profile: ProfileId,
    pub zonos_whole_reply: bool,
    pub zonos_stress: bool,
    pub zonos_rvc_voice: Option<SileroVoice>,
    pub auto_speak: bool,
}

impl Settings {
    pub const DEEPSEEK_FAST: &str = "deepseek-v4.1-flash-fast";

    pub fn current_rvc(&self) -> Option<RvcTuning> {
        self.rvc_tuning_for(self.silero_voice)
    }

    pub fn zonos_rvc(&self) -> Option<(SileroVoice, RvcTuning)> {
        let speaker = self.zonos_rvc_voice?;
        Some((speaker, self.rvc_tuning_for(speaker)?))
    }

    fn rvc_tuning_for(&self, speaker: SileroVoice) -> Option<RvcTuning> {
        speaker.is_rvc().then(|| {
            let mut tuning = self
                .rvc_tuning
                .get(&speaker)
                .copied()
                .unwrap_or_default();
            tuning.pitch = tuning.pitch.clamp(-4, 4);
            tuning
        })
    }

    pub fn use_silero_stress(&self) -> bool {
        cfg!(target_os = "macos")
            && self.silero_stress
            && self.tts_engine == TtsEngine::Silero
            && self.model.starts_with("deepseek-")
    }

    pub fn supports_intonation(&self) -> bool {
        cfg!(target_os = "macos")
            && self.tts_engine == TtsEngine::Silero
            && self.silero_version == SileroVersion::V56
    }

    pub fn intonation(&self) -> Intonation {
        if self.silero_voice.openvoice_profile().is_some() {
            self.openvoice_intonation
        } else {
            self.silero_intonation
        }
    }

    pub fn supports_smoothing(&self) -> bool {
        self.supports_intonation() && self.silero_voice == SileroVoice::Eugene
    }

    pub fn use_silero_focus(&self) -> bool {
        self.supports_intonation()
            && self.intonation() != Intonation::Neutral
            && self.model.starts_with("deepseek-")
    }

    pub fn fast_chat(&self) -> bool {
        self.quick_replies && self.model == Self::DEEPSEEK_FAST
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: "deepseek-v4.1-flash".into(),
            quick_replies: true,
            early_replies: false,
            topic: String::new(),
            prompt: "Ты голосовой собеседник. Отвечай по-русски, кратко и естественно. Формулируй ответ так, чтобы его было удобно слушать.".into(),
            voice: 2,
            tts_engine: TtsEngine::default(),
            silero_version: SileroVersion::default(),
            silero_stress: true,
            silero_max_quality: false,
            silero_smooth_eugene: false,
            silero_intonation: Intonation::default(),
            silero_voice: SileroVoice::Xenia,
            openvoice_source: OpenVoiceSource::default(),
            openvoice_intonation: Intonation::default(),
            rvc_tuning: Default::default(),
            tiny_voca_ru_voice: TinyVocaRuVoice::default(),
            xvibe_voice: XVibeVoice::default(),
            kokoro_ru_voice: KokoroRuVoice::default(),
            qwen_ru_profile: ProfileId::default(),
            qwen_size: QwenSize::default(),
            zonos_profile: if cfg!(windows) { ProfileId::Custom(uuid::Uuid::from_u128(0x740ede9fdf6c402fb0fb38006480e097)) } else { ProfileId::Eugene },
            zonos_whole_reply: false,
            zonos_stress: false,
            zonos_rvc_voice: None,
            auto_speak: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeySource {
    Keychain,
    Environment,
    File,
    Missing,
}

pub struct Store {
    path: PathBuf,
    dotenv: Vec<PathBuf>,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        let mut dotenv = vec![path.join(".env")];
        if let Ok(cwd) = std::env::current_dir() {
            dotenv.push(cwd.join(".env"));
        }
        // The build in the workspace can also be opened directly from Finder.
        if let Ok(binary) = std::env::current_exe() {
            dotenv.extend(
                binary
                    .ancestors()
                    .filter(|path| {
                        path.join("Cargo.toml").is_file() && path.join("speech/engine.py").is_file()
                    })
                    .map(|path| path.join(".env")),
            );
        }
        Self { path, dotenv }
    }

    pub fn load(&self) -> Result<Settings, String> {
        match std::fs::read(self.path.join("settings.json")) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|error| format!("Не удалось прочитать настройки: {error}")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(error) => Err(format!("Не удалось открыть настройки: {error}")),
        }
    }

    pub fn save(&self, mut settings: Settings) -> Result<(), String> {
        settings.model = settings
            .model
            .trim()
            .trim_start_matches("opencode-go/")
            .to_owned();
        settings.topic = settings.topic.trim().to_owned();
        settings.prompt = settings.prompt.trim().to_owned();
        if settings.model.is_empty()
            || settings.model.len() > 128
            || !settings
                .model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
            || settings.voice > 4
            || settings.topic.chars().count() > 240
            || settings.prompt.chars().count() > 8000
        {
            return Err("Проверьте ID модели, длину темы и промпта и выбранный голос.".into());
        }
        self.write(
            &self.path.join("settings.json"),
            &serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?,
        )
    }

    pub fn set_key(&self, key: Option<String>) -> Result<(), String> {
        let key = key.as_deref().map(str::trim).filter(|key| !key.is_empty());
        if key
            .is_some_and(|key| key.len() > 1024 || !key.bytes().all(|byte| byte.is_ascii_graphic()))
        {
            return Err("Вставьте API-ключ целиком, без пробелов и переносов строки.".into());
        }
        #[cfg(target_os = "macos")]
        {
            use security_framework::passwords::{delete_generic_password, set_generic_password};
            let result = match key {
                Some(key) => {
                    set_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, key.as_bytes())
                }
                None => {
                    delete_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).or_else(|error| {
                        if error.code() == -25300 {
                            Ok(())
                        } else {
                            Err(error)
                        }
                    })
                }
            };
            result
                .map_err(|error| format!("Не удалось обновить ключ в связке ключей macOS: {error}"))
        }
        #[cfg(windows)]
        {
            let result = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).and_then(
                |entry| match key {
                    Some(key) => entry.set_password(key),
                    None => match entry.delete_credential() {
                        Err(keyring::Error::NoEntry) => Ok(()),
                        result => result,
                    },
                },
            );
            result.map_err(|error| {
                format!("Не удалось обновить ключ в диспетчере учётных данных Windows: {error}")
            })
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let path = self.path.join("opencode-key");
            match key {
                Some(key) => self.write(&path, key.as_bytes()),
                None => match std::fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error.to_string()),
                },
            }
        }
    }

    pub fn key(&self) -> (Option<String>, KeySource) {
        if let Some(key) = self.stored_key() {
            return (Some(key), KeySource::Keychain);
        }
        self.external_key()
    }

    pub fn key_source(&self) -> KeySource {
        #[cfg(target_os = "macos")]
        {
            use security_framework::item::{ItemClass, ItemSearchOptions};
            let exists = ItemSearchOptions::new()
                .class(ItemClass::generic_password())
                .service(KEYCHAIN_SERVICE)
                .account(KEYCHAIN_ACCOUNT)
                .load_attributes(true)
                .search()
                .is_ok_and(|items| !items.is_empty());
            if exists {
                return KeySource::Keychain;
            }
        }
        #[cfg(not(target_os = "macos"))]
        if self.stored_key().is_some() {
            return KeySource::Keychain;
        }
        self.external_key().1
    }

    fn external_key(&self) -> (Option<String>, KeySource) {
        for name in KEY_NAMES {
            if let Ok(key) = std::env::var(name) {
                if !key.trim().is_empty() {
                    return (Some(key.trim().to_owned()), KeySource::Environment);
                }
            }
        }
        for path in &self.dotenv {
            if let Ok(entries) = dotenvy::from_path_iter(path) {
                let key = entries.flatten().find_map(|(name, value)| {
                    (KEY_NAMES.contains(&name.as_str()) && !value.trim().is_empty())
                        .then(|| value.trim().to_owned())
                });
                if let Some(key) = key {
                    return (Some(key), KeySource::File);
                }
            }
        }
        (None, KeySource::Missing)
    }

    #[cfg(target_os = "macos")]
    fn stored_key(&self) -> Option<String> {
        let bytes =
            security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
                .ok()?;
        String::from_utf8(bytes).ok().filter(|key| !key.is_empty())
    }

    #[cfg(windows)]
    fn stored_key(&self) -> Option<String> {
        keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .ok()?
            .get_password()
            .ok()
            .filter(|key| !key.is_empty())
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    fn stored_key(&self) -> Option<String> {
        std::fs::read_to_string(self.path.join("opencode-key"))
            .ok()
            .filter(|key| !key.is_empty())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&self.path)?;
            let mut temporary = tempfile::NamedTempFile::new_in(&self.path)?;
            temporary.write_all(bytes)?;
            temporary.persist(path)?;
            Ok(())
        };
        write().map_err(|error| format!("Не удалось сохранить настройки: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rvc_tuning_is_optional_and_independent_for_each_voice() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_owned());
        let mut settings: Settings =
            serde_json::from_str(r#"{"ttsEngine":"silero","sileroVoice":"burunov"}"#).unwrap();
        assert_eq!(settings.current_rvc(), Some(RvcTuning::default()));
        settings
            .rvc_tuning
            .insert(SileroVoice::Burunov, RvcTuning::LIVELY);
        settings.rvc_tuning.insert(
            SileroVoice::Klyukvin,
            RvcTuning {
                pitch: 3,
                ..Default::default()
            },
        );
        store.save(settings).unwrap();
        let mut saved = store.load().unwrap();
        assert_eq!(saved.current_rvc(), Some(RvcTuning::LIVELY));
        saved.silero_voice = SileroVoice::Klyukvin;
        assert_eq!(saved.current_rvc().unwrap().pitch, 3);
        saved.silero_voice = SileroVoice::Chonishvili;
        assert_eq!(saved.current_rvc(), Some(RvcTuning::default()));
        saved.silero_voice = SileroVoice::Aidar;
        assert_eq!(saved.current_rvc(), None);
    }

    #[test]
    fn quick_replies_default_on_for_existing_profiles_and_can_be_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_owned());
        std::fs::write(
            directory.path().join("settings.json"),
            r#"{"model":"deepseek-v4.1-flash-fast"}"#,
        )
        .unwrap();
        let mut settings = store.load().unwrap();
        assert!(settings.quick_replies);
        assert!(!settings.early_replies);
        settings.early_replies = true;
        settings.quick_replies = false;
        store.save(settings).unwrap();
        let saved = store.load().unwrap();
        assert!(!saved.quick_replies);
        assert!(saved.early_replies);
        assert!(!saved.fast_chat());
        assert_eq!(saved.model, Settings::DEEPSEEK_FAST);
    }

    #[test]
    fn uses_platform_default_until_an_engine_is_saved() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_owned());
        let expected = if cfg!(target_os = "macos") {
            TtsEngine::Silero
        } else {
            TtsEngine::Vosk
        };
        assert_eq!(store.load().unwrap().tts_engine, expected);

        std::fs::write(directory.path().join("settings.json"), r#"{"voice":4}"#).unwrap();
        assert_eq!(store.load().unwrap().tts_engine, expected);

        let mut settings = store.load().unwrap();
        settings.tts_engine = TtsEngine::Vosk;
        store.save(settings).unwrap();
        assert_eq!(store.load().unwrap().tts_engine, TtsEngine::Vosk);
    }

    #[test]
    fn remembers_each_russian_speaker_across_engine_switches() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_owned());
        let mut settings: Settings = serde_json::from_str(r#"{"ttsEngine":"silero"}"#).unwrap();
        assert_eq!(settings.tiny_voca_ru_voice, TinyVocaRuVoice::Female);
        assert_eq!(settings.xvibe_voice, XVibeVoice::MaleDeep);
        assert_eq!(settings.kokoro_ru_voice, KokoroRuVoice::Sveta);
        assert_eq!(settings.zonos_profile, ProfileId::Eugene);
        settings.kokoro_ru_voice = KokoroRuVoice::Dima;
        settings.tiny_voca_ru_voice = TinyVocaRuVoice::Male;
        assert_eq!(settings.qwen_size, QwenSize::Ru17);
        settings.qwen_size = QwenSize::Base06;
        assert_eq!(settings.qwen_ru_profile, ProfileId::Recording);
        let id = ProfileId::Custom(uuid::Uuid::new_v4());
        settings.xvibe_voice = XVibeVoice::Profile(id);
        settings.qwen_ru_profile = id;
        settings.zonos_profile = ProfileId::Xenia;
        for engine in [
            TtsEngine::Piper,
            TtsEngine::TinyVocaRu,
            TtsEngine::XVibePocketTts,
            TtsEngine::KokoroRu,
            TtsEngine::QwenRu,
            TtsEngine::Zonos3Mini,
        ] {
            settings.tts_engine = engine;
            store.save(settings).unwrap();
            settings = store.load().unwrap();
            assert_eq!(settings.tts_engine, engine);
            assert_eq!(settings.qwen_ru_profile, id);
            assert_eq!(settings.qwen_size, QwenSize::Base06);
            assert_eq!(settings.kokoro_ru_voice, KokoroRuVoice::Dima);
            assert_eq!(settings.tiny_voca_ru_voice, TinyVocaRuVoice::Male);
            assert_eq!(settings.xvibe_voice, XVibeVoice::Profile(id));
            assert_eq!(settings.zonos_profile, ProfileId::Xenia);
        }
    }

    #[test]
    fn retired_voice_engines_use_the_default_without_losing_settings() {
        for id in ["f5-ru", "audio8", "qwen"] {
            let settings: Settings = serde_json::from_value(serde_json::json!({
                "ttsEngine": id, "qwenSize": "0.6b", "qwenVoice": "ryan", "autoSpeak": false
            }))
            .unwrap();
            assert_eq!(settings.tts_engine, TtsEngine::default());
            assert_eq!(settings.qwen_size, QwenSize::Base06);
            assert!(!settings.auto_speak);
        }
    }

    #[test]
    fn keeps_legacy_vosk_voice_when_switching_engines() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::new(directory.path().to_owned());
        std::fs::write(
            directory.path().join("settings.json"),
            r#"{"voice":4,"autoSpeak":false,"topic":"Русский язык"}"#,
        )
        .unwrap();

        let mut settings = store.load().unwrap();
        assert!(matches!(settings.silero_voice, SileroVoice::Xenia));
        settings.tts_engine = TtsEngine::Silero;
        assert_eq!(settings.silero_version, SileroVersion::V56);
        assert!(settings.silero_stress);
        assert!(!settings.silero_max_quality);
        assert!(!settings.silero_smooth_eugene);
        settings.silero_smooth_eugene = true;
        settings.silero_max_quality = true;
        assert_eq!(settings.silero_intonation, Intonation::Neutral);
        settings.silero_intonation = Intonation::Conversational;
        settings.silero_stress = false;
        settings.silero_version = SileroVersion::V4;
        settings.silero_voice = SileroVoice::Eugene;
        store.save(settings).unwrap();

        let mut settings = store.load().unwrap();
        assert!(matches!(settings.tts_engine, TtsEngine::Silero));
        assert_eq!(settings.silero_version, SileroVersion::V4);
        assert!(!settings.silero_stress);
        assert!(settings.silero_max_quality);
        assert!(settings.silero_smooth_eugene);
        assert_eq!(settings.silero_intonation, Intonation::Conversational);
        assert!(matches!(settings.silero_voice, SileroVoice::Eugene));
        assert_eq!(settings.voice, 4);
        assert!(!settings.auto_speak);
        assert_eq!(settings.topic, "Русский язык");

        settings.tts_engine = TtsEngine::Vosk;
        store.save(settings).unwrap();
        let settings = store.load().unwrap();
        assert!(matches!(settings.tts_engine, TtsEngine::Vosk));
        assert_eq!(settings.silero_version, SileroVersion::V4);
        assert!(!settings.silero_stress);
        assert_eq!(settings.silero_intonation, Intonation::Conversational);
        assert!(matches!(settings.silero_voice, SileroVoice::Eugene));
    }
}
