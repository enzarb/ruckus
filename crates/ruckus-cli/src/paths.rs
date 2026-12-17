//! Where ruckus keeps its persistent per-user state, and how it writes it.
//!
//! The directory may be on a volume shared by several sandboxes, so files are replaced atomically
//! and read-modify-write updates take an advisory lock.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const CONFIG_DIR_ENV: &str = "RUCKUS_CONFIG_DIR";

/// `$RUCKUS_CONFIG_DIR`, else `<XDG config dir>/ruckus`. Holds `config.toml` and `credentials.json`.
pub fn config_dir() -> Option<PathBuf> {
    config_dir_from(std::env::var_os(CONFIG_DIR_ENV).map(PathBuf::from))
}

fn config_dir_from(explicit: Option<PathBuf>) -> Option<PathBuf> {
    explicit
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| dirs::config_dir().map(|d| d.join("ruckus")))
}

/// Replace `path` with `contents` atomically. With `private`, the file is readable by its owner
/// only; otherwise an existing file keeps its mode.
pub fn write_atomic(path: &Path, contents: &[u8], private: bool) -> io::Result<()> {
    // Follow a symlinked config file rather than replacing the link.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".ruckus-{}.tmp", uuid::Uuid::new_v4()));

    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        if !private && let Ok(meta) = std::fs::metadata(&target) {
            file.set_permissions(meta.permissions())?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Hold the lock that serializes updates to files in `path`'s directory until the guard is dropped.
/// Best effort: a filesystem without locks still gets atomic writes.
pub fn lock_for(path: &Path) -> io::Result<File> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join(".ruckus.lock"))?;
    let _ = file.lock();
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_config_dir_is_used_as_is() {
        assert_eq!(
            config_dir_from(Some("/creds/ruckus".into())),
            Some(PathBuf::from("/creds/ruckus"))
        );
        assert_ne!(config_dir_from(Some("".into())), Some(PathBuf::new()));
    }

    #[cfg(unix)]
    #[test]
    fn private_writes_replace_the_file_and_tighten_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/credentials.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_atomic(&path, b"new", true).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
