//! Soloist keeps tokens, databases and user state under --cache-dir too.
//! Only the inner audio buckets of the current account are disposable.
use crate::paths::AppDirs;
use serde::Deserialize;
use std::{fs, io, path::Path};

pub const DEFAULT_MB: u32 = 512;

pub fn limit(mb: u32) -> u32 {
    match mb {
        1..100 => DEFAULT_MB,
        _ => mb,
    }
}

pub fn deserialize_limit<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .map_or(DEFAULT_MB, limit))
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes directory junctions as well as symbolic links.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(m) if !linked(&m) && m.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other("unexpected Soloist cache directory")),
        Err(e) => Err(e),
    }
}

pub fn measure(dirs: &AppDirs, account: &str) -> io::Result<u64> {
    visit(dirs, account, false)
}

/// The backend waits for our child to exit before calling this.
pub fn clear(dirs: &AppDirs, account: &str) -> io::Result<u64> {
    visit(dirs, account, true)
}

fn visit(dirs: &AppDirs, account: &str, delete: bool) -> io::Result<u64> {
    let root = super::account_dir(dirs, account)
        .join("cache")
        .join("cache");
    let mut dir = dirs.state.clone();
    if !directory(&dir)? {
        return Ok(0);
    }
    for part in root.strip_prefix(&dirs.state).expect("under state") {
        dir.push(part);
        if !directory(&dir)? {
            return Ok(0);
        }
    }

    let mut bytes = 0u64;
    for bucket in fs::read_dir(root)? {
        let bucket = bucket?;
        let prefix = bucket.file_name();
        let Some(prefix) = prefix.to_str() else {
            continue;
        };
        if prefix.len() != 2
            || !prefix.bytes().all(|b| b.is_ascii_hexdigit())
            || !directory(&bucket.path())?
        {
            continue;
        }
        for entry in fs::read_dir(bucket.path())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".file")) else {
                continue;
            };
            if id.len() != 40
                || !id.starts_with(prefix)
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let meta = match entry.metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if linked(&meta) || !meta.is_file() {
                continue;
            }
            if delete {
                match fs::remove_file(entry.path()) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    result => result?,
                }
            }
            bytes = bytes.saturating_add(meta.len());
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_invalid_limits_and_custom_values() {
        use crate::settings::Settings;
        for (json, expected) in [
            ("{}", 512),
            (r#"{"soloist_cache_mb":99}"#, 512),
            (r#"{"soloist_cache_mb":-1}"#, 512),
            (r#"{"soloist_cache_mb":0}"#, 0),
            (r#"{"soloist_cache_mb":100}"#, 100),
            (r#"{"soloist_cache_mb":2167}"#, 2167),
        ] {
            let settings: Settings = serde_json::from_str(json).unwrap();
            assert_eq!(settings.soloist_cache_mb, expected);
            let round_trip: Settings = serde_json::from_str(&settings.encode().unwrap()).unwrap();
            assert_eq!(round_trip.soloist_cache_mb, expected);
            assert_eq!(
                round_trip.audio_cache_mb,
                Settings::default().audio_cache_mb
            );
        }
    }

    #[test]
    fn clear_is_scoped_to_recognized_audio_only() {
        let root = std::env::temp_dir().join(format!("soloist-cache-{}", rand::random::<u64>()));
        let dirs = AppDirs {
            state: root.clone(),
            config: root.join("config"),
            cache: root.join("cache"),
        };
        let data = |id| super::super::account_dir(&dirs, id);
        let bucket = |id| data(id).join("cache/cache/ab");
        let song = |id| bucket(id).join(format!("{}.file", "ab".repeat(20)));
        assert_eq!(measure(&dirs, "a").unwrap(), 0);
        for id in ["a", "b"] {
            fs::create_dir_all(bucket(id)).unwrap();
            fs::write(song(id), b"audio").unwrap();
        }
        let keep = [
            data("a").join("cache/client_token"),
            data("a").join("prefs"),
            bucket("a").join("other.file"),
            bucket("a").join(format!("{}.file", "cd".repeat(20))),
            dirs.settings_file(),
        ];
        fs::create_dir_all(&dirs.config).unwrap();
        for path in &keep {
            fs::write(path, b"keep").unwrap();
        }
        assert_eq!(measure(&dirs, "a").unwrap(), 5);
        assert_eq!(clear(&dirs, "a").unwrap(), 5);
        assert_eq!(clear(&dirs, "a").unwrap(), 0);
        assert_eq!(measure(&dirs, "b").unwrap(), 5);
        for path in &keep {
            assert_eq!(fs::read(path).unwrap(), b"keep");
        }
        #[cfg(unix)]
        {
            fs::rename(data("a"), root.join("old")).unwrap();
            std::os::unix::fs::symlink(data("b"), data("a")).unwrap();
            assert!(clear(&dirs, "a").is_err());
            assert!(song("b").exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
