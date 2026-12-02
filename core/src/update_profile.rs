//! Köprü'nün geçici Discord güncelleme adresini saklar ve geri alır.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const KEY: &str = "NEW_UPDATE_ENDPOINT";

#[derive(Serialize, Deserialize)]
enum Previous {
    Missing,
    Setting(Value),
}

#[derive(Serialize, Deserialize)]
struct Journal {
    managed: String,
    previous: Previous,
    original_file: bool,
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(Some(
        serde_json::from_slice(bytes).context("Discord profil ayarları geçerli JSON değil")?,
    ))
}

fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("ayar klasörü belirlenemedi")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), value)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Önce geri alma kaydını yazar. İşlem yarıda kalsa bile sonraki açılış
/// yalnızca Köprü'nün koyduğu adresi geri alabilir.
pub fn activate(settings: &Path, journal: &Path, repository: &str) -> Result<()> {
    if let Some(active) = read::<Journal>(journal)? {
        let values = read::<Map<String, Value>>(settings)?.unwrap_or_default();
        if active.managed == repository
            && values.get(KEY).and_then(Value::as_str) == Some(repository)
        {
            return Ok(());
        }
        restore(settings, journal)?;
    }

    let current = read::<Map<String, Value>>(settings)?;
    let original_file = current.is_some();
    let mut values = current.unwrap_or_default();
    let previous = values
        .remove(KEY)
        .map_or(Previous::Missing, Previous::Setting);
    write(
        journal,
        &Journal {
            managed: repository.to_owned(),
            previous,
            original_file,
        },
    )?;
    values.insert(KEY.to_owned(), Value::String(repository.to_owned()));
    write(settings, &values)
}

/// Kullanıcının bu sırada değiştirdiği ayarları korur.
pub fn restore(settings: &Path, journal: &Path) -> Result<bool> {
    let Some(saved) = read::<Journal>(journal)? else {
        return Ok(false);
    };

    let mut restored = false;
    if let Some(mut values) = read::<Map<String, Value>>(settings)? {
        if values.get(KEY).and_then(Value::as_str) == Some(saved.managed.as_str()) {
            match saved.previous {
                Previous::Missing => {
                    values.remove(KEY);
                }
                Previous::Setting(previous) => {
                    values.insert(KEY.to_owned(), previous);
                }
            }
            if values.is_empty() && !saved.original_file {
                fs::remove_file(settings)?;
            } else {
                write(settings, &values)?;
            }
            restored = true;
        }
    }
    fs::remove_file(journal)?;
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restores_previous_endpoint_after_interrupted_session_and_keeps_other_changes() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let journal = dir.path().join("journal.json");
        write(
            &settings,
            &json!({KEY: "https://user.example/", "THEME": "dark"}),
        )
        .unwrap();
        activate(&settings, &journal, "http://127.0.0.1/old/").unwrap();
        activate(&settings, &journal, "http://127.0.0.1/new/").unwrap();
        let mut during = read::<Map<String, Value>>(&settings).unwrap().unwrap();
        assert_eq!(during[KEY], "http://127.0.0.1/new/");
        during.insert("THEME".into(), json!("light"));
        write(&settings, &during).unwrap();
        assert!(restore(&settings, &journal).unwrap());
        let current = read::<Value>(&settings).unwrap().unwrap();
        assert_eq!(
            current,
            json!({KEY: "https://user.example/", "THEME": "light"})
        );
        assert!(!journal.exists());
    }

    #[test]
    fn keeps_endpoint_changed_by_user() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let journal = dir.path().join("journal.json");
        activate(&settings, &journal, "http://127.0.0.1/session/").unwrap();
        write(&settings, &json!({KEY: "https://user.example/"})).unwrap();
        assert!(!restore(&settings, &journal).unwrap());
        assert_eq!(
            read::<Value>(&settings).unwrap().unwrap()[KEY],
            "https://user.example/"
        );
    }
}
