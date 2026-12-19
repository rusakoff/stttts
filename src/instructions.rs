use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

const LIVE_OPENING: &str = "В живом разговоре отвечай коротко и естественно. ";
const OLD_LIVE_OPENING: &str = "В живом разговоре по возможности начни ответ с законченного предложения по существу длиной до семи слов. ";

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Instructions {
    pub general: String,
    pub live: String,
    pub context: String,
}

impl Default for Instructions {
    fn default() -> Self {
        Self {
            general: "Ты голосовой собеседник. Отвечай по-русски, кратко и естественно. Формулируй ответ так, чтобы его было удобно слушать.".into(),
            live: format!(
                "{LIVE_OPENING}Говори разговорными фразами, без вводных похвал и пересказа вопроса. Если нужно, добавь подробности."
            ),
            context: String::new(),
        }
    }
}

impl Instructions {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(raw) => {
                let mut instructions: Self = serde_json::from_slice(&raw)
                    .map_err(|error| format!("Не удалось прочитать инструкции: {error}"))?;
                if let Some(rest) = instructions.live.strip_prefix(OLD_LIVE_OPENING) {
                    instructions.live = format!("{LIVE_OPENING}{rest}");
                }
                Ok(instructions)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("Не удалось открыть инструкции: {error}")),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        fn write(path: &Path, data: &[u8]) -> io::Result<()> {
            let directory = path
                .parent()
                .expect("instructions file has a parent directory");
            std::fs::create_dir_all(directory)?;
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            file.write_all(data)?;
            file.persist(path)?;
            Ok(())
        }

        let data = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        write(path, &data).map_err(|error| format!("Не удалось сохранить инструкции: {error}"))
    }

    pub fn system_prompt(&self, live: bool) -> String {
        let context = self.context.trim();
        let context = if context.is_empty() {
            String::new()
        } else {
            format!("Дополнительная информация:\n{context}")
        };
        [
            self.general.trim(),
            if live { self.live.trim() } else { "" },
            context.as_str(),
        ]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_saved_instructions_drop_the_built_in_word_limit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model-instructions.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "general": "Мои инструкции",
                "live": format!("{OLD_LIVE_OPENING}Моё дополнение.")
            }))
            .unwrap(),
        )
        .unwrap();
        let saved = Instructions::load(&path).unwrap();
        assert_eq!(saved.live, format!("{LIVE_OPENING}Моё дополнение."));
        assert_eq!(saved.general, "Мои инструкции");
        assert!(saved.context.is_empty());
    }
}
