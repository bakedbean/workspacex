//! The real `wsx __tmux-exec` trampoline, run by a real tmux pane: the agent
//! gets the wrapped env, tmux keeps its own TERM, and no value reaches argv.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

struct Server<'a>(&'a Path);

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = tmux(self.0).arg("kill-server").output();
    }
}

fn tmux(dir: &Path) -> Command {
    let mut c = Command::new(std::env::var("WSX_TMUX_BIN").unwrap_or_else(|_| "tmux".into()));
    c.env("TMUX_TMPDIR", dir)
        .env("TERM", "xterm-256color")
        .env_remove("TMUX");
    c
}

#[test]
fn pane_gets_wrapped_env_and_keeps_tmux_term() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    if tmux(&dir).arg("-V").output().is_err() {
        eprintln!("tmux not installed; skipping");
        return;
    }
    let _server = Server(&dir);

    let mut inner = portable_pty::CommandBuilder::new("sh");
    inner.cwd(&dir);
    inner.args([
        "-c",
        r#"printf '%s|%s|%s' "$SECRET_X" "$MULTI" "$TERM" > out; sleep 5"#,
    ]);
    inner.env("SECRET_X", "s3cr3t-value");
    inner.env("MULTI", "a\nb");
    inner.env("TERM", "outer-terminal");
    let run_dir = dir.join("run");
    let wrapped = wsx::pty::tmux::wrap_in_tmux_in(
        &inner,
        "t",
        &run_dir,
        Path::new(env!("CARGO_BIN_EXE_wsx")),
    )
    .unwrap();

    let argv: Vec<String> = wrapped
        .get_argv()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(!argv.iter().any(|a| a.contains("s3cr3t-value")));
    // `new-session -A` would attach; run detached with the same tail instead.
    let tail = &argv[argv.iter().position(|a| a == "--").unwrap()..];
    let status = tmux(&dir)
        .args(["new-session", "-d", "-s", "t", "-c"])
        .arg(&dir)
        .args(tail)
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.join("out");
    for _ in 0..50 {
        if std::fs::metadata(&out).is_ok_and(|m| m.len() > 0) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let seen = std::fs::read_to_string(&out).expect("agent never ran");
    let (vals, term) = seen.rsplit_once('|').unwrap();
    assert_eq!(vals, "s3cr3t-value|a\nb");
    assert_ne!(term, "outer-terminal", "tmux must keep the pane's TERM");
    assert!(
        std::fs::read_dir(&run_dir).unwrap().next().is_none(),
        "env file must be consumed"
    );
}
