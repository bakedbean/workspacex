//! Hand a tmux pane its environment through a private file instead of argv.
//!
//! `tmux new-session -e K=V` puts every variable on the client's command
//! line, where `ps` shows it to anyone on the machine (API keys included).
//! Instead wsx writes the variables to a 0600 file and starts the pane with
//! `wsx __tmux-exec <file> -- <argv>`, which loads, deletes, then execs.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The hidden subcommand `main` intercepts before normal CLI parsing.
pub const SUBCOMMAND: &str = "__tmux-exec";

/// `<app_dir>/run`, created 0700.
pub fn run_dir() -> PathBuf {
    crate::config::Dirs::discover().app_dir().join("run")
}

/// Write `vars` as NUL-terminated `K=V` records to `<dir>/<session>.env`,
/// mode 0600, replacing any file a previous spawn left behind.
pub fn write_env_file<'a>(
    dir: &Path,
    session: &str,
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = dir.join(format!("{session}.env"));
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    let mut buf = Vec::new();
    for (k, v) in vars {
        buf.extend_from_slice(k.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(v.as_bytes());
        buf.push(0);
    }
    f.write_all(&buf)?;
    Ok(path)
}

/// Parse a file written by `write_env_file`.
pub fn parse_env_file(bytes: &[u8]) -> Vec<(OsString, OsString)> {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    bytes
        .split(|b| *b == 0)
        .filter(|rec| !rec.is_empty())
        .filter_map(|rec| {
            let eq = rec.iter().position(|b| *b == b'=')?;
            #[cfg(unix)]
            let (k, v) = (
                OsStr::from_bytes(&rec[..eq]),
                OsStr::from_bytes(&rec[eq + 1..]),
            );
            #[cfg(not(unix))]
            let (k, v) = (
                OsStr::new(std::str::from_utf8(&rec[..eq]).ok()?),
                OsStr::new(std::str::from_utf8(&rec[eq + 1..]).ok()?),
            );
            Some((k.to_owned(), v.to_owned()))
        })
        .collect()
}

/// `args` is everything after the subcommand: `<file> -- <program> [args…]`.
/// Loads and deletes the file, then replaces this process with the program.
/// Only returns on failure.
pub fn run(args: &[String]) -> std::io::Error {
    let (file, rest) = match args {
        [file, sep, rest @ ..] if sep == "--" && !rest.is_empty() => (file, rest),
        _ => {
            return std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("usage: wsx {SUBCOMMAND} <env-file> -- <program> [args...]"),
            );
        }
    };
    let vars = match std::fs::read(file) {
        Ok(bytes) => parse_env_file(&bytes),
        Err(e) => return e,
    };
    let _ = std::fs::remove_file(file);
    let mut cmd = std::process::Command::new(&rest[0]);
    cmd.args(&rest[1..]).envs(vars);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.exec()
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => std::process::exit(s.code().unwrap_or(1)),
            Err(e) => e,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_round_trips_values_with_newlines_and_equals() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_env_file(
            dir.path(),
            "wsx-r-w",
            [("A", "1"), ("MULTI", "x\ny=z"), ("EMPTY", "")],
        )
        .unwrap();
        let parsed = parse_env_file(&std::fs::read(&path).unwrap());
        let parsed: Vec<(String, String)> = parsed
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
            .collect();
        assert_eq!(
            parsed,
            [
                ("A".into(), "1".into()),
                ("MULTI".into(), "x\ny=z".into()),
                ("EMPTY".into(), "".into())
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn env_file_and_dir_are_owner_only_and_replace_stale_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("run");
        write_env_file(&dir, "s", [("OLD", "1")]).unwrap();
        let path = write_env_file(&dir, "s", [("NEW", "2")]).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(std::fs::read(&path).unwrap(), b"NEW=2\0");
    }

    #[test]
    fn run_rejects_missing_separator_or_program() {
        let e = run(&["f".into(), "--".into()]);
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        let e = run(&["f".into(), "prog".into()]);
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    }
}
