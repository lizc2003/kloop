//! Path spellings shared by the CLI, permissions, and the TUI: lexical
//! normalization, `~` expansion, and the inverse contraction for display.
//!
//! These are lexical by contract — they never stat or canonicalize, because the
//! caller may be judging a path that does not exist yet. A caller that needs
//! the physical target resolves it separately.

use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// Resolve `.`/`..` lexically, anchoring relative paths at `cwd`.
pub fn lexically_normalize(cwd: &Path, raw: &Path) -> PathBuf {
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cwd.join(raw)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Expand a leading `~` or `~/…` with `home`. A bare `~` is the home
/// directory; `~user` is not a spelling kloop expands and is left alone.
pub fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return PathBuf::from(raw);
    };
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

/// Render a path for a fix a human will paste into a shell: contract the
/// process home to `~/` and quote the remainder as one POSIX word when it
/// contains anything outside a small safe set (whitespace, quotes, shell
/// metacharacters and non-ASCII included). Other platforms get the native
/// path, matching the `chmod`/symlink fixes that only appear on Unix.
pub fn shell_path(path: &Path) -> String {
    if !cfg!(unix) {
        return path.display().to_string();
    }
    let (prefix, rest) = match std::env::home_dir()
        .and_then(|home| path.strip_prefix(&home).ok().map(Path::to_path_buf))
        .filter(|relative| !relative.as_os_str().is_empty())
    {
        Some(relative) => ("~/", relative.display().to_string()),
        None => ("", path.display().to_string()),
    };
    let plain = rest.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@' | ':' | ',')
    });
    if plain {
        format!("{prefix}{rest}")
    } else {
        format!("{prefix}'{}'", rest.replace('\'', "'\\''"))
    }
}

/// `path` with the process home directory written as `~`, for banners and
/// listings. This uses `std::env::home_dir()` like the rest of kloop — on Unix
/// that reads `$HOME`, on Windows `USERPROFILE` — so the banner names the same
/// home the permission layer judged.
pub fn display_with_tilde(path: &Path) -> String {
    display_with_tilde_at(path, std::env::home_dir().as_deref())
}

fn display_with_tilde_at(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix(home)
    {
        return if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.display())
        };
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_folds_dot_and_dotdot_without_touching_disk() {
        assert_eq!(
            lexically_normalize(Path::new("/work"), Path::new("a/./b/../c")),
            PathBuf::from("/work/a/c")
        );
        assert_eq!(
            lexically_normalize(Path::new("/work"), Path::new("/other/../abs")),
            PathBuf::from("/abs")
        );
        // A relative path with an empty anchor keeps its own shape.
        assert_eq!(
            lexically_normalize(Path::new(""), Path::new("a/../b")),
            PathBuf::from("b")
        );
    }

    #[test]
    fn tilde_expansion_uses_only_the_given_home() {
        let home = Path::new("/home/u");
        assert_eq!(expand_tilde("~", Some(home)), PathBuf::from("/home/u"));
        assert_eq!(
            expand_tilde("~/repo/file", Some(home)),
            PathBuf::from("/home/u/repo/file")
        );
        assert_eq!(
            expand_tilde("~other/file", Some(home)),
            PathBuf::from("~other/file")
        );
        assert_eq!(expand_tilde("~/repo", None), PathBuf::from("~/repo"));
    }

    /// 修法里的路径要能原样贴进 shell：白名单之外的字符一律整体加单引号，家目录缩成 `~/`。
    #[cfg(unix)]
    #[test]
    fn shell_paths_quote_anything_outside_a_safe_set() {
        // A container or CI may set HOME to /tmp or /; then /tmp is contracted
        // rather than quoted and the expected strings below do not apply.
        let tmp_is_outside_home = match std::env::home_dir() {
            Some(home) => !Path::new("/tmp").starts_with(&home),
            None => true,
        };
        if tmp_is_outside_home {
            assert_eq!(
                shell_path(Path::new("/tmp/a-b_c.d/x+y@z:1,2")),
                "/tmp/a-b_c.d/x+y@z:1,2"
            );
            for (raw, quoted) in [
                ("/tmp/work(1)/p", "'/tmp/work(1)/p'"),
                ("/tmp/a&b", "'/tmp/a&b'"),
                ("/tmp/dir[1]", "'/tmp/dir[1]'"),
                ("/tmp/a*b?c", "'/tmp/a*b?c'"),
                ("/tmp/#x ~y !z", "'/tmp/#x ~y !z'"),
                ("/tmp/项目", "'/tmp/项目'"),
                ("/tmp/it's", "'/tmp/it'\\''s'"),
            ] {
                assert_eq!(shell_path(Path::new(raw)), quoted, "{raw}");
            }
        }
        if let Some(home) = std::env::home_dir() {
            assert_eq!(shell_path(&home.join(".kloop/x")), "~/.kloop/x");
            assert_eq!(shell_path(&home.join("a b")), "~/'a b'");
        }
    }

    #[test]
    fn display_contracts_the_process_home() {
        let Some(home) = std::env::home_dir() else {
            return;
        };
        assert_eq!(display_with_tilde(&home), "~");
        assert_eq!(display_with_tilde(&home.join("repo")), "~/repo");
        assert_eq!(
            display_with_tilde_at(&home.join("repo"), None),
            home.join("repo").display().to_string()
        );
    }
}
