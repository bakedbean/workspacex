//! Hand a tmux pane its environment through a private file instead of argv.
//!
//! `tmux new-session -e K=V` puts every variable on the client's command
//! line, where `ps` shows it to anyone on the machine (API keys included).
//! Instead wsx writes the variables to a 0600 file and starts the pane with
//! `wsx __tmux-exec <file> -- <argv>`, which loads, deletes, then execs.
//! The file is consumed, so tmux `respawn-pane` of such a pane won't work.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The hidden subcommand `main` intercepts before normal CLI parsing.
pub const SUBCOMMAND: &str = "__tmux-exec";

/// `<app_dir>/run`, created 0700.
pub fn run_dir() -> PathBuf {
    crate::config::Dirs::discover().app_dir().join("run")
}

/// Files older than this are orphans (tmux failed to start, or `-A`
/// attached and ignored the command); the next write sweeps them.
const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

/// Write `vars` as NUL-terminated `K=V` records to a fresh 0600 file in
/// `dir`, unique per launch so concurrent spawns of one session never share
/// or delete each other's file.
pub fn write_env_file<'a>(
    dir: &Path,
    session: &str,
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    sweep_stale(dir);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!(
        "{session}.{}-{nanos}-{}.env",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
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

fn sweep_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = path.extension().is_some_and(|e| e == "env")
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > STALE_AFTER);
        if stale {
            let _ = std::fs::remove_file(path);
        }
    }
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
/// Only returns on failure; errors name the file or program, never values.
pub fn run(args: &[OsString]) -> std::io::Error {
    let (file, rest) = match args {
        [file, sep, rest @ ..] if sep == "--" && !rest.is_empty() => (file, rest),
        _ => {
            return std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("usage: wsx {SUBCOMMAND} <env-file> -- <program> [args...]"),
            );
        }
    };
    let ctx = |what: &str, e: std::io::Error| {
        std::io::Error::new(
            e.kind(),
            format!("{what} {}: {e}", Path::new(file).display()),
        )
    };
    let vars = match std::fs::read(file) {
        Ok(bytes) => parse_env_file(&bytes),
        Err(e) => return ctx("read", e),
    };
    if let Err(e) = std::fs::remove_file(file) {
        eprintln!("wsx {SUBCOMMAND}: {}", ctx("remove", e));
    }
    let mut cmd = std::process::Command::new(&rest[0]);
    cmd.args(&rest[1..]).envs(vars);
    let exec_err = |e: std::io::Error| {
        std::io::Error::new(
            e.kind(),
            format!("exec {}: {e}", Path::new(&rest[0]).display()),
        )
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        exec_err(cmd.exec())
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => std::process::exit(s.code().unwrap_or(1)),
            Err(e) => exec_err(e),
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
    fn env_files_are_owner_only_and_unique_per_launch() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("run");
        let a = write_env_file(&dir, "s", [("A", "1")]).unwrap();
        let b = write_env_file(&dir, "s", [("B", "2")]).unwrap();
        assert_ne!(a, b);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&a), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(std::fs::read(&a).unwrap(), b"A=1\0");
        assert_eq!(std::fs::read(&b).unwrap(), b"B=2\0");
    }

    #[test]
    fn write_sweeps_stale_env_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("orphan.env");
        let keep = dir.path().join("notes.txt");
        std::fs::write(&old, b"X=1\0").unwrap();
        std::fs::write(&keep, b"").unwrap();
        let past = std::time::SystemTime::now() - STALE_AFTER * 2;
        for p in [&old, &keep] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(past)
                .unwrap();
        }
        let fresh = write_env_file(dir.path(), "s", []).unwrap();
        assert!(!old.exists());
        assert!(keep.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn run_rejects_missing_separator_or_program() {
        let e = run(&["f".into(), "--".into()]);
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        let e = run(&["f".into(), "prog".into()]);
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        let e = run(&["/nonexistent/x.env".into(), "--".into(), "true".into()]);
        assert!(e.to_string().contains("/nonexistent/x.env"));
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    }
}
