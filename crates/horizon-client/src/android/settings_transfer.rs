//! One-time import from the Android file picker. Never changes an existing profile.
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::Path,
};

const NAMES: &[&str] = &[
    "options.txt",
    "horizon-graphics.txt",
    "horizon-touch.json",
    "horizon-keypad.json",
];
const MAX_BYTES: u64 = 2 * 1024 * 1024;

pub fn import<R: Read>(home: &Path, inputs: Vec<(String, R)>) -> Result<u32, String> {
    let mut files = BTreeMap::new();
    if inputs.is_empty() || inputs.len() > NAMES.len() {
        return Err("Выберите файлы из Configuration".into());
    }
    for (name, reader) in inputs {
        if !NAMES.contains(&name.as_str()) || files.contains_key(&name) {
            return Err("Выберите только четыре файла настроек или часть из них".into());
        }
        let mut bytes = Vec::new();
        reader
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.is_empty()
            || bytes.len() as u64 > MAX_BYTES
            || bytes.contains(&0)
            || std::str::from_utf8(&bytes).is_err()
            || (name.ends_with(".json")
                && !serde_json::from_slice::<serde_json::Value>(&bytes)
                    .is_ok_and(|v| v.is_object()))
        {
            return Err(format!("Не удалось прочитать {name}"));
        }
        files.insert(name, bytes);
    }
    let profiles = home.join("profiles");
    fs::create_dir_all(&profiles).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(&profiles)
        .map_err(|e| e.to_string())?
        .is_symlink()
    {
        return Err("Папка профилей недоступна".into());
    }
    for id in 1..=10000 {
        let dir = profiles.join(format!("profile-{id}"));
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
        for (name, bytes) in files {
            if let Err(e) = fs::write(dir.join(name), bytes) {
                let _ = fs::remove_dir_all(&dir);
                return Err(e.to_string());
            }
        }
        return Ok(id);
    }
    Err("Нет свободного профиля".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_is_scoped_to_four_settings_and_a_new_profile() {
        let home = std::env::temp_dir().join(format!(
            "turbo-migrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let old = home.join("profiles/profile-1/options.txt");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, "old").unwrap();
        for bad in [
            "../options.txt",
            "account.json",
            "sessions",
            "android-launcher.json",
            "client.jar",
            "servers.dat",
        ] {
            assert!(import(&home, vec![(bad.into(), b"x".as_slice())]).is_err());
        }
        assert!(
            import(
                &home,
                vec![("horizon-touch.json".into(), b"invalid".as_slice())]
            )
            .is_err()
        );
        assert!(
            import(
                &home,
                vec![(
                    "options.txt".into(),
                    vec![1; MAX_BYTES as usize + 1].as_slice()
                )]
            )
            .is_err()
        );
        assert!(import(&home, vec![("options.txt".into(), b"test".as_slice()); 2]).is_err());
        let id = import(
            &home,
            NAMES
                .iter()
                .map(|name| (name.to_string(), b"{}".as_slice()))
                .collect(),
        )
        .unwrap();
        assert_eq!(id, 2);
        assert_eq!(fs::read_to_string(old).unwrap(), "old");
        for name in NAMES {
            assert_eq!(
                fs::read_to_string(home.join("profiles/profile-2").join(name)).unwrap(),
                "{}"
            );
        }
        fs::remove_dir_all(home).unwrap();
    }
}
