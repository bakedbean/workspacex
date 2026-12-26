//! The part of a synced workspace git doesn't carry: its metadata, its
//! agents' transcripts and the ignored files the repo opted in
//! (`sync_include`), as one tar archive.
//!
//! ```text
//! manifest.json
//! transcripts/<session id>.jsonl
//! transcripts/<session id>/…      subagents and tool results
//! include/<path in the worktree>
//! ```
//!
//! An archive comes from another machine, so reading one trusts nothing: it
//! is unpacked to a staging directory, and any entry that isn't a plain file
//! at a plain relative path under those roots fails the whole read.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Bump when an older wsx could not make sense of a bundle.
pub const VERSION: u32 = 1;

const MANIFEST: &str = "manifest.json";
const TRANSCRIPTS: &str = "transcripts";
const INCLUDE: &str = "include";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub slug: String,
    pub branch: String,
    pub yolo: bool,
    /// Where the workspace was, for telling its agents that it moved.
    pub worktree: PathBuf,
    pub os: String,
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub recap: Recap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    /// `AgentKind::display_name`.
    pub kind: String,
    pub ordinal: i64,
    pub primary: bool,
    /// `None`: this agent's conversation doesn't travel, so it starts fresh.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Bodies of messages queued for it but not delivered yet.
    #[serde(default)]
    pub queued: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recap {
    pub goal: Option<String>,
    pub state: Option<String>,
    pub next: Option<String>,
    pub goal_short: Option<String>,
    pub state_short: Option<String>,
    pub next_short: Option<String>,
}

fn bad(why: impl std::fmt::Display) -> Error {
    Error::UserInput(format!("bad sync bundle: {why}"))
}

/// Whether `path` only goes down from where it starts, and not into a `.git`
/// (whose hooks and config would run code).
pub(super) fn is_plain(path: &Path) -> bool {
    path.components().next().is_some()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(n) if !n.eq_ignore_ascii_case(".git")))
}

/// A session id used as a file name.
pub(super) fn check_session_id(id: &str) -> Result<()> {
    if !id.is_empty()
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Ok(());
    }
    Err(bad(format!("{id:?} is not a session id")))
}

/// The first symlink among the directories leading to `root/rel`.
fn symlinked_parent(root: &Path, rel: &Path) -> Option<PathBuf> {
    let mut dir = root.to_path_buf();
    rel.parent()?.components().find_map(|part| {
        dir.push(part);
        dir.is_symlink().then(|| dir.clone())
    })
}

/// The paths of a `sync_include` value, separated by commas or newlines.
pub fn parse_include(text: &str) -> Result<Vec<String>> {
    let paths = text.split([',', '\n']).map(str::trim);
    let paths: Vec<String> = paths.filter(|p| !p.is_empty()).map(String::from).collect();
    paths.iter().try_for_each(|p| check_include(p))?;
    Ok(paths)
}

fn check_include(path: &str) -> Result<()> {
    if is_plain(Path::new(path)) {
        return Ok(());
    }
    Err(Error::UserInput(format!(
        "sync_include: {path:?} is not a path inside the worktree"
    )))
}

/// Every regular file under `root/rel`, or `rel` itself, as paths below
/// `root`. Symlinks are skipped, not followed.
fn files_under(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let meta = match std::fs::symlink_metadata(root.join(rel)) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.is_file() {
        out.push(rel.to_path_buf());
    } else if meta.is_dir() {
        for entry in std::fs::read_dir(root.join(rel))? {
            files_under(root, &rel.join(entry?.file_name()), out)?;
        }
    }
    Ok(())
}

fn append<W: Write>(tar: &mut tar::Builder<W>, name: &Path, mode: u32, data: &[u8]) -> Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(mode);
    header.set_size(data.len() as u64);
    tar.append_data(&mut header, name, data)?;
    Ok(())
}

/// What a bundle holds besides its manifest: transcript files, below
/// `transcripts`, and included ones, below `worktree`.
fn files(
    manifest: &Manifest,
    transcripts: &Path,
    worktree: &Path,
    include: &[String],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut talks = Vec::new();
    for id in manifest.agents.iter().filter_map(|a| a.session_id.as_ref()) {
        check_session_id(id)?;
        files_under(transcripts, Path::new(&format!("{id}.jsonl")), &mut talks)?;
        files_under(transcripts, Path::new(id), &mut talks)?;
    }
    let mut included = Vec::new();
    for path in include {
        check_include(path)?;
        // Symlinks inside an included directory are skipped below; one on the
        // way to it would lead out of the worktree.
        if let Some(link) = symlinked_parent(worktree, Path::new(path)) {
            return Err(Error::UserInput(format!(
                "sync_include: {path:?} goes through the symlink {}",
                link.display()
            )));
        }
        files_under(worktree, Path::new(path), &mut included)?;
    }
    included.retain(|f| is_plain(f));
    for list in [&mut talks, &mut included] {
        list.sort();
        list.dedup();
    }
    Ok((talks, included))
}

/// A number that changes when a file the bundle would hold does, going by
/// size and time, without reading any.
pub fn files_stamp(
    manifest: &Manifest,
    transcripts: &Path,
    worktree: &Path,
    include: &[String],
) -> Result<u64> {
    use std::hash::{Hash, Hasher};
    let (talks, included) = files(manifest, transcripts, worktree, include)?;
    let mut hash = std::hash::DefaultHasher::new();
    let all = talks.iter().map(|f| (transcripts, f));
    for (root, f) in all.chain(included.iter().map(|f| (worktree, f))) {
        f.hash(&mut hash);
        if let Ok(m) = std::fs::metadata(root.join(f)) {
            (m.len(), m.modified().ok()).hash(&mut hash);
        }
    }
    Ok(hash.finish())
}

/// Write a bundle. `transcripts` is the directory holding the agents'
/// `<session id>.jsonl` files; `include` lists paths in `worktree`. What
/// doesn't exist is left out: a new session has no transcript yet.
pub fn write(
    out: impl Write,
    manifest: &Manifest,
    transcripts: &Path,
    worktree: &Path,
    include: &[String],
) -> Result<()> {
    let mut tar = tar::Builder::new(out);
    append(
        &mut tar,
        Path::new(MANIFEST),
        0o600,
        &serde_json::to_vec(manifest)?,
    )?;
    let (talks, included) = files(manifest, transcripts, worktree, include)?;
    // Each file is read whole before its header is written, because a running
    // agent may still be appending to it.
    for f in &talks {
        let data = std::fs::read(transcripts.join(f))?;
        append(&mut tar, &Path::new(TRANSCRIPTS).join(f), 0o600, &data)?;
    }
    for f in &included {
        let path = worktree.join(f);
        let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
        append(
            &mut tar,
            &Path::new(INCLUDE).join(f),
            mode,
            &std::fs::read(&path)?,
        )?;
    }
    tar.into_inner()?.flush()?;
    Ok(())
}

pub(super) fn create_dirs(dir: &Path) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    Ok(())
}

/// Unpack a bundle into `staging`, which must not exist yet, and return its
/// manifest. On an error the caller removes `staging`.
pub fn read(input: impl Read, staging: &Path) -> Result<Manifest> {
    if staging.exists() {
        return Err(bad(format!("{} already exists", staging.display())));
    }
    create_dirs(staging)?;
    let mut tar = tar::Archive::new(input);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if entry.header().entry_type() != tar::EntryType::Regular {
            return Err(bad(format!("{} is not a plain file", path.display())));
        }
        let known = path == Path::new(MANIFEST)
            || ((path.starts_with(TRANSCRIPTS) || path.starts_with(INCLUDE))
                && path.components().count() > 1);
        if !is_plain(&path) || !known {
            return Err(bad(format!("unexpected path {}", path.display())));
        }
        let to = staging.join(&path);
        create_dirs(to.parent().unwrap_or(staging))?;
        let mode = entry.header().mode()? & 0o777;
        // `create_new`: a repeated entry fails instead of replacing the first.
        let mut file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&to)?;
        std::io::copy(&mut entry, &mut file)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode | 0o600))?;
    }
    parse_manifest(&std::fs::read(staging.join(MANIFEST)).map_err(|_| bad("it has no manifest"))?)
}

/// A bundle's manifest, without unpacking the rest. [`write`] puts it first.
pub fn read_manifest(input: impl Read) -> Result<Manifest> {
    let mut tar = tar::Archive::new(input);
    let mut entry = tar.entries()?.next().ok_or_else(|| bad("it is empty"))??;
    if entry.path()? != Path::new(MANIFEST) {
        return Err(bad("it doesn't start with a manifest"));
    }
    let mut text = Vec::new();
    entry.read_to_end(&mut text)?;
    parse_manifest(&text)
}

fn parse_manifest(manifest: &[u8]) -> Result<Manifest> {
    // The version first: a newer manifest may not parse as ours.
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    let v: Versioned = serde_json::from_slice(manifest)?;
    if v.version != VERSION {
        return Err(bad(format!(
            "it has version {} and this wsx reads version {VERSION}; \
             upgrade the older of the two machines",
            v.version
        )));
    }
    let manifest: Manifest = serde_json::from_slice(manifest)?;
    for id in manifest.agents.iter().filter_map(|a| a.session_id.as_ref()) {
        check_session_id(id)?;
    }
    Ok(manifest)
}

/// Put the files of a bundle unpacked by [`read`] in place: transcripts in
/// `transcripts`, included files in `worktree`, replacing older versions.
/// Only paths in `include`, this machine's own list, are written to the
/// worktree.
///
/// No snapshot has these files, so a version that would be lost is first
/// copied to `aside`, below `transcripts` or `include`. One that the new
/// version merely continues, as a transcript does, is not. Returns whether
/// anything was put aside.
pub fn install(
    staging: &Path,
    transcripts: &Path,
    worktree: &Path,
    include: &[String],
    aside: &Path,
) -> Result<bool> {
    let mut kept = false;
    let mut files = Vec::new();
    files_under(&staging.join(TRANSCRIPTS), Path::new(""), &mut files)?;
    for f in files.drain(..) {
        let from = staging.join(TRANSCRIPTS).join(&f);
        kept |= put_aside(&from, transcripts, &f, &aside.join(TRANSCRIPTS))?;
        place(&from, transcripts, &f)?;
    }
    files_under(&staging.join(INCLUDE), Path::new(""), &mut files)?;
    for f in files
        .iter()
        .filter(|f| include.iter().any(|i| f.starts_with(i)))
    {
        let from = staging.join(INCLUDE).join(f);
        kept |= put_aside(&from, worktree, f, &aside.join(INCLUDE))?;
        place(&from, worktree, f)?;
    }
    Ok(kept)
}

/// Copy `root/rel` to `aside/rel` unless `from`, about to replace it, starts
/// with all of it.
fn put_aside(from: &Path, root: &Path, rel: &Path, aside: &Path) -> Result<bool> {
    let old = match std::fs::symlink_metadata(root.join(rel)) {
        // `place` refuses the parents that are symlinks.
        Ok(m) if m.is_file() => std::fs::read(root.join(rel))?,
        _ => return Ok(false),
    };
    let mut start = Vec::new();
    std::fs::File::open(from)?
        .take(old.len() as u64)
        .read_to_end(&mut start)?;
    if start == old {
        return Ok(false);
    }
    let to = aside.join(rel);
    create_dirs(to.parent().unwrap_or(aside))?;
    std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&to)?
        .write_all(&old)?;
    Ok(true)
}

/// Copy `from` to `root/rel` by way of a temporary file, so a reader never
/// sees half of it. Refuses to go through a symlink below `root`.
fn place(from: &Path, root: &Path, rel: &Path) -> Result<()> {
    let to = root.join(rel);
    if let Some(link) = symlinked_parent(root, rel) {
        return Err(Error::UserInput(format!(
            "can't write {}: {} is a symlink",
            to.display(),
            link.display()
        )));
    }
    create_dirs(to.parent().unwrap_or(root))?;
    let mut tmp = to.clone().into_os_string();
    tmp.push(format!(".wsx-{:016x}", rand::random::<u64>()));
    let mut from = std::fs::File::open(from)?;
    let mode = from.metadata()?.permissions().mode() & 0o777;
    // `create_new` neither follows a symlink nor reuses a file already there.
    let mut out = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let placed = std::io::copy(&mut from, &mut out)
        .and_then(|_| out.set_permissions(std::fs::Permissions::from_mode(mode)))
        .and_then(|()| std::fs::rename(&tmp, &to));
    if placed.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(placed?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";

    fn manifest() -> Manifest {
        Manifest {
            version: VERSION,
            slug: "s".into(),
            branch: "me/s".into(),
            yolo: true,
            worktree: "/old/place".into(),
            os: "macos".into(),
            agents: vec![Agent {
                kind: "claude".into(),
                ordinal: 1,
                primary: true,
                session_id: Some(ID.into()),
                queued: vec!["hi".into()],
            }],
            tags: vec!["t".into()],
            recap: Recap {
                goal: Some("g".into()),
                ..Default::default()
            },
        }
    }

    fn put(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_bundle_round_trips_to_other_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let d = |s: &str| tmp.path().join(s);
        put(d("tr").join(format!("{ID}.jsonl")), "talk");
        put(d("tr").join(ID).join("subagents/x.jsonl"), "sub");
        put(d("tr/someone-else.jsonl"), "private");
        put(d("wt/.env"), "KEY=1");
        put(d("wt/certs/a/key"), "k");
        put(d("wt/other"), "no");
        std::fs::set_permissions(d("wt/.env"), std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", d("wt/certs/link")).unwrap();
        let include: Vec<String> = [".env", "certs", "missing"].map(String::from).into();

        let mut buf = Vec::new();
        write(&mut buf, &manifest(), &d("tr"), &d("wt"), &include).unwrap();
        assert_eq!(read(&buf[..], &d("staging")).unwrap(), manifest());
        put(d("wt2/.env"), "OLD");
        install(&d("staging"), &d("tr2"), &d("wt2"), &include, &d("aside")).unwrap();

        let text = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        let transcript = d("tr2").join(format!("{ID}.jsonl"));
        assert_eq!(text(transcript.clone()), "talk");
        assert_eq!(mode(&transcript), 0o600);
        assert_eq!(text(d("tr2").join(ID).join("subagents/x.jsonl")), "sub");
        assert_eq!(text(d("wt2/.env")), "KEY=1");
        assert_eq!(mode(&d("wt2/.env")), 0o640);
        assert_eq!(text(d("wt2/certs/a/key")), "k");
        for absent in ["tr2/someone-else.jsonl", "wt2/other", "wt2/certs/link"] {
            assert!(!d(absent).exists(), "{absent}");
        }
        assert_eq!(
            std::fs::read_dir(d("wt2")).unwrap().count(),
            2,
            "no leftovers"
        );
    }

    #[test]
    fn a_session_without_a_transcript_is_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let mut buf = Vec::new();
        let none = tmp.path().join("none");
        write(&mut buf, &manifest(), &none, &none, &[]).unwrap();
        read(&buf[..], &tmp.path().join("s")).unwrap();
        install(&tmp.path().join("s"), &none, &none, &[], &none).unwrap();
    }

    /// An archive with a valid manifest and one entry named exactly `name`.
    fn hostile(name: &str, kind: tar::EntryType) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let json = serde_json::to_vec(&manifest()).unwrap();
        append(&mut tar, Path::new(MANIFEST), 0o600, &json).unwrap();
        let mut h = tar::Header::new_gnu();
        // Written raw: the safe setters refuse `..`.
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.set_entry_type(kind);
        h.set_mode(0o644);
        if kind != tar::EntryType::Regular {
            h.set_link_name("/etc/passwd").unwrap();
        }
        h.set_size(0);
        h.set_cksum();
        tar.append(&h, &[][..]).unwrap();
        tar.into_inner().unwrap()
    }

    #[test]
    fn hostile_entries_fail_the_whole_read() {
        use tar::EntryType::{Link, Regular, Symlink};
        let tmp = tempfile::tempdir().unwrap();
        for (i, (name, kind)) in [
            ("include/../../escape", Regular),
            ("../escape", Regular),
            ("/abs", Regular),
            ("elsewhere/x", Regular),
            ("include", Regular),
            ("include/.git/hooks/pre-commit", Regular),
            ("include/sub/.GIT/config", Regular),
            ("include/link", Symlink),
            ("include/hard", Link),
            (MANIFEST, Regular),
        ]
        .into_iter()
        .enumerate()
        {
            let staging = tmp.path().join(format!("in/{i}"));
            assert!(read(&hostile(name, kind)[..], &staging).is_err(), "{name}");
        }
        assert!(!tmp.path().join("escape").exists() && !tmp.path().join("in/escape").exists());
        let fine = hostile("include/ok", Regular);
        read(&fine[..], &tmp.path().join("ok")).unwrap();
    }

    #[test]
    fn other_versions_and_bad_session_ids_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = |json: &str| {
            let mut tar = tar::Builder::new(Vec::new());
            append(&mut tar, Path::new(MANIFEST), 0o600, json.as_bytes()).unwrap();
            tar.into_inner().unwrap()
        };
        let newer = archive(r#"{"version":99,"all":"different"}"#);
        let err = read(&newer[..], &tmp.path().join("a"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("upgrade"), "{err}");
        let mut m = manifest();
        m.agents[0].session_id = Some("../x".into());
        let evil = archive(&serde_json::to_string(&m).unwrap());
        assert!(read(&evil[..], &tmp.path().join("b")).is_err());
        assert!(write(Vec::new(), &m, tmp.path(), tmp.path(), &[]).is_err());
    }

    #[test]
    fn an_include_path_through_a_symlink_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let d = |s: &str| tmp.path().join(s);
        put(d("outside/data"), "private");
        std::fs::create_dir_all(d("wt")).unwrap();
        std::os::unix::fs::symlink(d("outside"), d("wt/link")).unwrap();
        let mut buf = Vec::new();
        let include = ["link/data".to_string()];
        assert!(write(&mut buf, &manifest(), &d("tr"), &d("wt"), &include).is_err());
        assert!(!String::from_utf8_lossy(&buf).contains("private"));
    }

    #[test]
    fn installing_never_leaves_the_worktree_or_its_include_list() {
        let tmp = tempfile::tempdir().unwrap();
        let d = |s: &str| tmp.path().join(s);
        put(d("s/include/dir/x"), "x");
        std::fs::create_dir_all(d("wt")).unwrap();
        install(&d("s"), &d("tr"), &d("wt"), &["other".into()], &d("aside")).unwrap();
        assert!(!d("wt/dir").exists(), "not in this machine's list");
        std::fs::create_dir_all(d("outside")).unwrap();
        std::os::unix::fs::symlink(d("outside"), d("wt/dir")).unwrap();
        assert!(install(&d("s"), &d("tr"), &d("wt"), &["dir".into()], &d("aside")).is_err());
        assert!(!d("outside/x").exists());
        for path in ["../x", "/etc", "", ".git/config", "a/../b"] {
            let r = write(Vec::new(), &manifest(), &d("tr"), &d("wt"), &[path.into()]);
            assert!(r.is_err(), "{path:?}");
        }
    }

    #[test]
    fn only_files_that_would_be_lost_are_put_aside() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, root, aside) = (
            tmp.path().join("from"),
            tmp.path().join("root"),
            tmp.path().join("aside"),
        );
        std::fs::create_dir(&root).unwrap();
        std::fs::write(&from, "one\ntwo\n").unwrap();
        let put = |old: &str| {
            std::fs::write(root.join("f"), old).unwrap();
            put_aside(&from, &root, Path::new("f"), &aside).unwrap()
        };
        assert!(!put("one\n"), "continued");
        assert!(!put("one\ntwo\n"), "the same");
        assert!(!put_aside(&from, &root, Path::new("none"), &aside).unwrap());
        assert!(!aside.exists());
        assert!(put("one\nother\n"));
        let kept = std::fs::read_to_string(aside.join("f")).unwrap();
        assert_eq!(kept, "one\nother\n");
        assert!(
            put_aside(&from, &root, Path::new("f"), &aside).is_err(),
            "never over another"
        );
    }
}
