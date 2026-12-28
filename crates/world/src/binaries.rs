//! Finding the PostgreSQL programs.

use std::path::{Path, PathBuf};

/// The folder that contains `initdb` and `postgres`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binaries {
    folder: PathBuf,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BinariesError {
    #[error("PG_BIN is set to {0}, but that folder does not contain both initdb and postgres")]
    BadSetting(PathBuf),
    #[error("cannot find initdb and postgres; set PG_BIN to the folder that contains them, for example /usr/lib/postgresql/16/bin")]
    NotFound,
}

impl Binaries {
    /// Look in `PG_BIN`, then in `PATH`, then where Debian and Ubuntu put them (newest first).
    pub fn find() -> Result<Binaries, BinariesError> {
        let path: Vec<PathBuf> =
            std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
        Binaries::find_in(std::env::var_os("PG_BIN").map(PathBuf::from), path, Path::new("/usr/lib/postgresql"))
    }

    fn find_in(setting: Option<PathBuf>, path: Vec<PathBuf>, debian: &Path) -> Result<Binaries, BinariesError> {
        let complete = |folder: &PathBuf| folder.join("initdb").is_file() && folder.join("postgres").is_file();
        if let Some(folder) = setting.filter(|folder| !folder.as_os_str().is_empty()) {
            // A relative folder would stop working when a program is started elsewhere.
            let folder = std::path::absolute(&folder).unwrap_or(folder);
            return if complete(&folder) { Ok(Binaries { folder }) } else { Err(BinariesError::BadSetting(folder)) };
        }
        let mut versions: Vec<(u32, PathBuf)> = std::fs::read_dir(debian)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| Some((entry.file_name().to_str()?.parse().ok()?, entry.path().join("bin"))))
            .collect();
        versions.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
        path.into_iter()
            .chain(versions.into_iter().map(|(_, folder)| folder))
            .find(complete)
            .map(|folder| Binaries { folder })
            .ok_or(BinariesError::NotFound)
    }

    #[must_use]
    pub fn program(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_setting_wins_and_the_newest_version_is_next() {
        let root = std::env::temp_dir().join(format!("crashwalk-test-binaries-{}", std::process::id()));
        let make = |name: &str| {
            let folder = root.join(name);
            fs::create_dir_all(&folder).unwrap();
            for program in ["initdb", "postgres"] {
                fs::write(folder.join(program), "").unwrap();
            }
            folder
        };
        let (v9, v16) = (make("debian/9/bin"), make("debian/16/bin"));
        let on_path = make("path");
        let debian = root.join("debian");
        let folder = |setting: Option<&PathBuf>, path: Vec<PathBuf>, debian: &Path| {
            Binaries::find_in(setting.cloned(), path, debian).map(|b| b.folder)
        };
        assert_eq!(folder(Some(&v9), vec![on_path.clone()], &debian), Ok(v9));
        assert_eq!(folder(None, vec![root.clone(), on_path.clone()], &debian), Ok(on_path));
        assert_eq!(folder(None, vec![root.clone()], &debian), Ok(v16));
        assert_eq!(folder(None, vec![], &root), Err(BinariesError::NotFound));
        assert_eq!(folder(Some(&root), vec![], &debian), Err(BinariesError::BadSetting(root.clone())));
        fs::remove_dir_all(&root).unwrap();
    }
}
