//! Persist only the opaque EventKit calendar keys chosen in the source picker.
//! Never select a substitute after a calendar is removed or access is revoked.
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(
        calendar_sync_providers::profile_dirs()?
            .config_dir()
            .join("device-selection-v1.json"),
    )
}
fn valid(keys: &[String]) -> bool {
    keys.len() <= 512
        && keys
            .iter()
            .all(|k| k.len() == 32 && k.bytes().all(|x| x.is_ascii_hexdigit()))
        && keys.iter().collect::<BTreeSet<_>>().len() == keys.len()
}
fn load(path: &Path) -> Option<Vec<String>> {
    let stat = path.symlink_metadata().ok()?;
    if !stat.is_file() || stat.len() > 32768 {
        return None;
    }
    serde_json::from_slice::<Vec<String>>(&fs::read(path).ok()?)
        .ok()
        .filter(|v| valid(v))
}
fn save(path: &Path, keys: &[String]) -> io::Result<()> {
    if !valid(keys) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let folder = path.parent().ok_or(io::ErrorKind::NotFound)?;
    fs::create_dir_all(folder)?;
    let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
    tmp.write_all(&serde_json::to_vec(keys)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
pub(super) fn restore() -> Vec<String> {
    file().and_then(|p| load(&p)).unwrap_or_default()
}
pub(super) fn remember(keys: &[String]) -> io::Result<()> {
    save(&file().ok_or(io::ErrorKind::NotFound)?, keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_roundtrips_and_never_falls_back_to_all() {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path().join("selection.json");
        let keys = vec!["b".repeat(32), "3".repeat(32)];
        assert!(load(&p).is_none());
        save(&p, &keys).unwrap();
        assert_eq!(load(&p).unwrap(), keys);
        assert!(save(&p, &["a".repeat(32), "a".repeat(32)]).is_err());
        assert!(save(&p, &["name@example.invalid".into()]).is_err());
        assert_eq!(load(&p).unwrap(), keys);
        save(&p, &[]).unwrap();
        assert!(load(&p).unwrap().is_empty());
        fs::write(&p, b"[null]").unwrap();
        assert!(load(&p).is_none());
    }
}
