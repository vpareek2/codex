use codex_utils_absolute_path::AbsolutePathBuf;
use dirs::home_dir;
use std::ffi::OsStr;
use std::path::PathBuf;

const VPCODEX_HOME: &str = "/Users/veer/Master/lib/vpcodex/.vpcodex";

/// Returns the path to the Codex configuration directory, which can be
/// specified by the `CODEX_HOME` environment variable. If not set, defaults to
/// `~/.codex`.
///
/// - If `CODEX_HOME` is set, the value must exist and be a directory. The
///   value will be canonicalized and this function will Err otherwise.
/// - If `CODEX_HOME` is not set, this function does not verify that the
///   directory exists.
pub fn find_codex_home() -> std::io::Result<AbsolutePathBuf> {
    let codex_home_env = std::env::var("CODEX_HOME")
        .ok()
        .filter(|val| !val.is_empty());
    let argv0 = std::env::args_os().next();
    find_codex_home_from_env_and_argv0(codex_home_env.as_deref(), argv0.as_deref())
}

fn find_codex_home_from_env_and_argv0(
    codex_home_env: Option<&str>,
    argv0: Option<&OsStr>,
) -> std::io::Result<AbsolutePathBuf> {
    // Honor the `CODEX_HOME` environment variable when it is set to allow users
    // (and tests) to override the default location.
    match codex_home_env {
        Some(val) => {
            let path = PathBuf::from(val);
            let metadata = std::fs::metadata(&path).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("CODEX_HOME points to {val:?}, but that path does not exist"),
                ),
                _ => std::io::Error::new(
                    err.kind(),
                    format!("failed to read CODEX_HOME {val:?}: {err}"),
                ),
            })?;

            if !metadata.is_dir() {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("CODEX_HOME points to {val:?}, but that path is not a directory"),
                ))
            } else {
                let canonical = path.canonicalize().map_err(|err| {
                    std::io::Error::new(
                        err.kind(),
                        format!("failed to canonicalize CODEX_HOME {val:?}: {err}"),
                    )
                })?;
                AbsolutePathBuf::from_absolute_path(canonical)
            }
        }
        None => {
            let p = if is_vpcodex_argv0(argv0) {
                PathBuf::from(VPCODEX_HOME)
            } else {
                let mut p = home_dir().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "Could not find home directory",
                    )
                })?;
                p.push(".codex");
                p
            };
            AbsolutePathBuf::from_absolute_path(p)
        }
    }
}

fn is_vpcodex_argv0(argv0: Option<&OsStr>) -> bool {
    argv0
        .and_then(|argv0| std::path::Path::new(argv0).file_stem())
        .is_some_and(|stem| stem == "vpcodex")
}

#[cfg(test)]
mod tests {
    use super::VPCODEX_HOME;
    use super::find_codex_home_from_env_and_argv0;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use dirs::home_dir;
    use pretty_assertions::assert_eq;
    use std::fs;
    use std::io::ErrorKind;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn find_codex_home_env_missing_path_is_fatal() {
        let temp_home = TempDir::new().expect("temp home");
        let missing = temp_home.path().join("missing-codex-home");
        let missing_str = missing
            .to_str()
            .expect("missing codex home path should be valid utf-8");

        let err = find_codex_home_from_env_and_argv0(Some(missing_str), Some("vpcodex".as_ref()))
            .expect_err("missing CODEX_HOME");
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(
            err.to_string().contains("CODEX_HOME"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_codex_home_env_file_path_is_fatal() {
        let temp_home = TempDir::new().expect("temp home");
        let file_path = temp_home.path().join("codex-home.txt");
        fs::write(&file_path, "not a directory").expect("write temp file");
        let file_str = file_path
            .to_str()
            .expect("file codex home path should be valid utf-8");

        let err = find_codex_home_from_env_and_argv0(Some(file_str), Some("vpcodex".as_ref()))
            .expect_err("file CODEX_HOME");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(
            err.to_string().contains("not a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_codex_home_env_valid_directory_canonicalizes() {
        let temp_home = TempDir::new().expect("temp home");
        let temp_str = temp_home
            .path()
            .to_str()
            .expect("temp codex home path should be valid utf-8");

        let resolved = find_codex_home_from_env_and_argv0(Some(temp_str), Some("vpcodex".as_ref()))
            .expect("valid CODEX_HOME");
        let expected = temp_home
            .path()
            .canonicalize()
            .expect("canonicalize temp home");
        let expected = AbsolutePathBuf::from_absolute_path(expected).expect("absolute home");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn find_codex_home_without_env_uses_default_home_dir() {
        let resolved = find_codex_home_from_env_and_argv0(
            /*codex_home_env*/ None,
            Some("codex".as_ref()),
        )
        .expect("default CODEX_HOME");
        let mut expected = home_dir().expect("home dir");
        expected.push(".codex");
        let expected = AbsolutePathBuf::from_absolute_path(expected).expect("absolute home");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn find_codex_home_without_env_uses_vpcodex_home_for_vpcodex() {
        let resolved = find_codex_home_from_env_and_argv0(
            /*codex_home_env*/ None,
            Some("vpcodex".as_ref()),
        )
        .expect("vpcodex CODEX_HOME");
        let expected = AbsolutePathBuf::from_absolute_path(PathBuf::from(VPCODEX_HOME))
            .expect("absolute vpcodex home");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn find_codex_home_without_env_uses_vpcodex_home_for_path_to_vpcodex() {
        let resolved = find_codex_home_from_env_and_argv0(
            /*codex_home_env*/ None,
            Some("/tmp/vpcodex".as_ref()),
        )
        .expect("vpcodex CODEX_HOME");
        let expected = AbsolutePathBuf::from_absolute_path(PathBuf::from(VPCODEX_HOME))
            .expect("absolute vpcodex home");
        assert_eq!(resolved, expected);
    }
}
