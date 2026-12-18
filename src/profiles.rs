use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::microphone::{pcm_wave, pcm_wave_at, resample};
use crate::speech::Speech;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileId {
    #[default]
    Recording,
    Eugene,
    Aidar,
    Xenia,
    Baya,
    Custom(Uuid),
}

impl ProfileId {
    pub fn key(self) -> String {
        match self {
            Self::Recording => "recording".into(),
            Self::Eugene => "eugene".into(),
            Self::Aidar => "aidar".into(),
            Self::Xenia => "xenia".into(),
            Self::Baya => "baya".into(),
            Self::Custom(id) => id.simple().to_string(),
        }
    }
}

pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    pub description: &'static str,
}

pub struct Sample {
    pub name: String,
    pub transcript: String,
    pub wav: Vec<u8>,
}

fn has_sample(dir: &Path) -> bool {
    dir.join("recording.wav").is_file()
        && fs::read_to_string(dir.join("recording.txt")).is_ok_and(|s| !s.trim().is_empty())
}

pub fn library(root: &Path) -> Vec<Profile> {
    use ProfileId::*;
    let mut profiles = Vec::new();
    if has_sample(root) {
        profiles.push(Profile {
            id: Recording,
            name: "Ведущий".into(),
            description: "Голос из записи",
        });
    }
    for (id, name, description) in [
        (Eugene, "Евгений", "Низкий, спокойный"),
        (Aidar, "Айдар", "Живой, разговорный"),
        (Xenia, "Ксения", "Мягкий, тёплый"),
        (Baya, "Бая", "Звонкий, дикторский"),
    ] {
        profiles.push(Profile {
            id,
            name: name.into(),
            description,
        });
    }
    let builtins = profiles.len();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let key = entry.file_name();
            let Some(key) = key.to_str() else { continue };
            let Ok(uuid) = Uuid::parse_str(key) else {
                continue;
            };
            let id = Custom(uuid);
            if id.key() != key || !has_sample(&entry.path()) {
                continue;
            }
            if let Ok(name) = fs::read_to_string(entry.path().join("name.txt")) {
                if !name.trim().is_empty() {
                    profiles.push(Profile {
                        id,
                        name: name.trim().to_owned(),
                        description: "Моя запись",
                    });
                }
            }
        }
    }
    profiles[builtins..].sort_by_key(|p| p.name.to_lowercase());
    profiles
}

pub fn save(root: &Path, sample: &Sample) -> Result<ProfileId, String> {
    let name = sample.name.trim();
    let text = sample.transcript.trim();
    if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
        return Err("Введите название длиной до 40 символов.".into());
    }
    if !text.chars().any(char::is_alphabetic) || text.chars().count() > 600 {
        return Err("Укажите текст записи длиной до 600 символов.".into());
    }
    if library(root)
        .iter()
        .any(|p| p.name.to_lowercase() == name.to_lowercase())
    {
        return Err("Такое название уже есть. Выберите другое.".into());
    }
    let id = ProfileId::Custom(Uuid::new_v4());
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(root)?;
        let temp = tempfile::Builder::new()
            .prefix(".import-")
            .tempdir_in(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))?;
        }
        fs::write(temp.path().join("recording.wav"), &sample.wav)?;
        fs::write(temp.path().join("recording.txt"), text)?;
        fs::write(temp.path().join("name.txt"), name)?;
        fs::rename(temp.path(), root.join(id.key()))
    };
    write().map_err(|e| format!("Не удалось сохранить голос. {e}"))?;
    Ok(id)
}

pub fn remove(root: &Path, id: ProfileId) -> Result<(), String> {
    let dir = root.join(id.key());
    if !matches!(id, ProfileId::Custom(_)) || !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err("Этот голос нельзя удалить.".into());
    }
    // Only files created by the importer, never the source media.
    for file in ["recording.wav", "recording.txt", "name.txt"] {
        fs::remove_file(dir.join(file)).map_err(|e| format!("Не удалось удалить голос. {e}"))?;
    }
    fs::remove_dir(dir).map_err(|e| format!("Не удалось удалить папку голоса. {e}"))
}

const RATE: usize = 24000;

pub fn prepare(path: &Path, speech: &Speech) -> Result<Sample, String> {
    if !path.is_file() {
        return Err("Выберите локальный файл с речью.".into());
    }
    let ffmpeg = ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .unwrap_or("ffmpeg");
    let output = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(path)
        .args([
            "-map", "0:a:0", "-t", "15", "-ac", "1", "-ar", "24000", "-f", "s16le", "pipe:1",
        ])
        .output()
        .map_err(|_| "Для импорта установите FFmpeg командой brew install ffmpeg.")?;
    if !output.status.success() {
        return Err("Не удалось прочитать звуковую дорожку.".into());
    }
    let samples: Vec<i16> = output
        .stdout
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]))
        .collect();
    let samples = trim(&samples)?;
    let mono: Vec<f32> = samples.iter().map(|&x| x as f32 / 32768.0).collect();
    let audio = pcm_wave(&resample(&mono, mono.len() * 2 / 3));
    let transcript = if speech.gigaam_ready() {
        speech.transcribe(audio).unwrap_or_default()
    } else {
        String::new()
    };
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .take(40)
        .collect();
    Ok(Sample {
        name,
        transcript,
        wav: pcm_wave_at(samples, RATE as u32),
    })
}

fn trim(samples: &[i16]) -> Result<&[i16], String> {
    let step = RATE / 50;
    let peaks: Vec<_> = samples
        .chunks(step)
        .map(|part| part.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0))
        .collect();
    let threshold = (peaks.iter().max().copied().unwrap_or(0) / 40).max(100);
    let audible = |v: &u16| *v > threshold;
    let Some(start) = peaks.iter().position(audible) else {
        return Err("В записи не слышно речи.".into());
    };
    let mut end = peaks.iter().rposition(audible).unwrap() + 1;
    // Prefer a pause over cutting through a word at the 15 second limit.
    if samples.len() >= RATE * 15
        && let Some(at) = peaks[..end]
            .windows(8)
            .rposition(|w| w.iter().all(|v| !audible(v)))
        && let Some(last) = peaks[..at].iter().rposition(audible)
        && last >= start + 8 * 50
    {
        end = last + 1;
    }
    if end - start < 3 * 50 || peaks[start..end].iter().filter(|v| audible(v)).count() < 50 {
        return Err("Слишком мало речи. Выберите запись с 3–15 секундами чистого голоса.".into());
    }
    Ok(&samples[start.saturating_sub(5) * step..((end + 6) * step).min(samples.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_preserves_original_and_handles_untrusted_names() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert_eq!(library(root).len(), 4);
        fs::write(root.join("recording.wav"), b"original").unwrap();
        fs::write(root.join("recording.txt"), "Привет!").unwrap();
        assert_eq!(library(root)[0].id, ProfileId::Recording);
        let sample = Sample {
            name: "../Второй голос".into(),
            transcript: "Здравствуйте!".into(),
            wav: pcm_wave_at(&[5; 200], 24000),
        };
        let id = save(root, &sample).unwrap();
        assert_eq!(library(root)[5].id, id);
        assert!(root.join(id.key()).join("recording.wav").is_file());
        assert!(save(root, &sample).is_err());
        assert!(remove(root, ProfileId::Recording).is_err());
        assert!(remove(root, ProfileId::Eugene).is_err());
        remove(root, id).unwrap();
        assert_eq!(library(root).len(), 5);
        assert_eq!(fs::read(root.join("recording.wav")).unwrap(), b"original");
    }

    #[test]
    fn import_rejects_silence_and_short_clips_and_ends_on_a_pause() {
        assert!(trim(&vec![0; RATE * 6]).is_err());
        assert!(trim(&vec![800; RATE * 2]).is_err());
        let mut data = vec![900; RATE * 15];
        data[..RATE].fill(0);
        data[RATE * 12..RATE * 13].fill(0);
        let selected = trim(&data).unwrap();
        assert!(selected.len() > RATE * 11 && selected.len() < RATE * 12);
        assert_eq!(selected[0], 0);
        assert_eq!(selected.last(), Some(&0));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "requires local speech models and EFIR_TEST_VOICE_MEDIA"]
    fn import_media_and_switch_profiles_in_one_worker() {
        use std::os::unix::fs::symlink;
        let root = std::path::PathBuf::from(std::env::var_os("EFIR_TEST_SPEECH_ROOT").unwrap());
        let temp = tempfile::tempdir().unwrap();
        for name in [
            "runtime",
            "models",
            "ready-v2",
            "ready-qwen-ru-v1",
            "qwen-ru-runtime",
        ] {
            symlink(root.join(name), temp.path().join(name)).unwrap();
        }
        let speech = Speech::new(
            temp.path().into(),
            std::env::var_os("EFIR_TEST_SPEECH_SCRIPT").unwrap().into(),
        );
        let path = std::env::var_os("EFIR_TEST_VOICE_MEDIA").unwrap();
        let mut sample = prepare(Path::new(&path), &speech).unwrap();
        assert!(!sample.transcript.is_empty());
        assert_eq!(&sample.wav[24..28], &24000u32.to_le_bytes());
        sample.name = "Тест импорта".to_owned();
        let dir = speech.profiles_dir();
        let id = save(&dir, &sample).unwrap();
        let synth = |profile| {
            let mut pcm = vec![];
            speech
                .stream_voice(
                    crate::speech::Voice::QwenRu(profile, crate::settings::QwenSize::Ru17),
                    "Добрый день! Как ваши дела?",
                    true,
                    |data| {
                        pcm.extend(data);
                        true
                    },
                )
                .unwrap();
            assert!(pcm.len() > 44100);
            pcm
        };
        let original = synth(id);
        assert!(original != synth(ProfileId::Eugene));
        assert!(original == synth(id));
        remove(&dir, id).unwrap();
        assert_eq!(library(&dir).len(), 4);
        assert!(Path::new(&path).is_file());
    }
}
