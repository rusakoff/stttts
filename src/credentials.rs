use std::path::PathBuf;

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Keychain,
    Environment,
    File,
    Missing,
}

pub struct Store {
    #[cfg(not(any(target_os = "macos", windows)))]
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
                        path.join("Cargo.toml").is_file()
                            && path.join("speech/models.json").is_file()
                    })
                    .map(|path| path.join(".env")),
            );
        }
        Self {
            #[cfg(not(any(target_os = "macos", windows)))]
            path,
            dotenv,
        }
    }

    pub fn save_key(&self, key: &str) -> Result<KeySource, String> {
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("Вставьте API-ключ целиком, без пробелов и переносов строки.".into());
        }

        #[cfg(target_os = "macos")]
        security_framework::passwords::set_generic_password(
            KEYCHAIN_SERVICE,
            KEYCHAIN_ACCOUNT,
            key.as_bytes(),
        )
        .map_err(|error| format!("Не удалось сохранить ключ в Связке ключей macOS: {error}"))?;

        #[cfg(windows)]
        keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .and_then(|entry| entry.set_password(key))
            .map_err(|error| {
                format!("Не удалось сохранить ключ в диспетчере учётных данных Windows: {error}")
            })?;

        #[cfg(not(any(target_os = "macos", windows)))]
        {
            use std::io::Write;
            let write = || -> std::io::Result<()> {
                std::fs::create_dir_all(&self.path)?;
                let mut file = tempfile::NamedTempFile::new_in(&self.path)?;
                file.write_all(key.as_bytes())?;
                file.persist(self.path.join("opencode-key"))?;
                Ok(())
            };
            write().map_err(|error| format!("Не удалось сохранить ключ: {error}"))?;
        }

        Ok(KeySource::Keychain)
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
}
