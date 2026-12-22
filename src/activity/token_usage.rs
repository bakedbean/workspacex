//! Tokens a Claude Code session has spent, its subagents included.
//!
//! This is a running total, unlike `WorkspaceEvents::context_tokens`, which
//! is how full the main agent's context window is right now. A subagent has
//! a context window of its own, so it never shows in that figure; what it
//! spent is only in its own transcript, beside the parent's (see
//! [`super::subagents`] for the layout). Compaction requests are in neither:
//! Claude Code logs them, for the main agent and subagents alike, in
//! `subagents/model-calls/calls.jsonl.record`.
//!
//! One response spans several transcript lines, each repeating its usage,
//! and forked subagents can start from copies of the same lines. So usage is
//! kept by response id across the whole session and counted once.
//!
//! [`scan`] runs on every poll. Transcripts only grow, so it keeps its place
//! in each file and reads just what was appended.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Token counts by how they were processed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Usage {
    /// Everything processed, cache reads included.
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.cache_write)
            .saturating_add(self.cache_read)
            .saturating_add(self.output)
    }

    pub fn plus(self, o: Usage) -> Usage {
        self.zip(o, u64::saturating_add)
    }

    fn zip(self, o: Usage, f: impl Fn(u64, u64) -> u64) -> Usage {
        Usage {
            input: f(self.input, o.input),
            cache_write: f(self.cache_write, o.cache_write),
            cache_read: f(self.cache_read, o.cache_read),
            output: f(self.output, o.output),
        }
    }

    fn from_json(usage: &Value) -> Usage {
        let field = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
        Usage {
            input: field("input_tokens"),
            cache_write: field("cache_creation_input_tokens"),
            cache_read: field("cache_read_input_tokens"),
            output: field("output_tokens"),
        }
    }
}

/// What a session has spent, split by who spent it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUsage {
    pub main: Usage,
    /// Every subagent the session ever ran, finished ones included.
    pub subagents: Usage,
}

impl SessionUsage {
    pub fn combined(&self) -> Usage {
        self.main.plus(self.subagents)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spender {
    Main,
    Subagent,
}

/// What has been read of one session so far.
#[derive(Default)]
struct Ledger {
    /// How far into each file has been read, always to a line's end.
    offsets: HashMap<PathBuf, u64>,
    /// Usage by response id.
    responses: HashMap<String, (Spender, Usage)>,
    /// Who each line of the model-call log belongs to, by line uuid. Only
    /// a call's first line names its agent; the rest link back to it.
    call_owners: HashMap<String, Spender>,
    usage: SessionUsage,
}

/// A ledger not scanned for this long is dropped: its session was replaced,
/// or its workspace is gone or no longer polled. Should the session come
/// back, reading it again gives the same totals.
const LEDGER_IDLE: Duration = Duration::from_secs(10 * 60);

struct Tracked {
    ledger: Arc<Mutex<Ledger>>,
    last_scan: Instant,
}

/// What [`scan`] has read, by session file.
static LEDGERS: LazyLock<Mutex<HashMap<PathBuf, Tracked>>> = LazyLock::new(Default::default);

/// The tokens spent so far by the Claude session whose transcript is
/// `session_file`.
pub fn scan(session_file: &Path) -> std::io::Result<SessionUsage> {
    // The map is held only for the lookup: a first read of a long session
    // must not hold up the others.
    let ledger = {
        let mut ledgers = LEDGERS.lock().unwrap_or_else(PoisonError::into_inner);
        checkout(&mut ledgers, session_file, Instant::now())
    };
    let mut ledger = ledger.lock().unwrap_or_else(PoisonError::into_inner);
    ledger.update(session_file)
}

/// `session_file`'s ledger, marked as used at `now`, dropping any that have
/// sat idle past [`LEDGER_IDLE`].
fn checkout(
    ledgers: &mut HashMap<PathBuf, Tracked>,
    session_file: &Path,
    now: Instant,
) -> Arc<Mutex<Ledger>> {
    ledgers.retain(|_, t| now.saturating_duration_since(t.last_scan) < LEDGER_IDLE);
    let tracked = ledgers
        .entry(session_file.to_path_buf())
        .or_insert_with(|| Tracked {
            ledger: Arc::default(),
            last_scan: now,
        });
    tracked.last_scan = now;
    tracked.ledger.clone()
}

impl Ledger {
    fn update(&mut self, session_file: &Path) -> std::io::Result<SessionUsage> {
        // The main transcript goes first, so a response a subagent copied
        // from it is already the main agent's.
        let mut files = vec![(session_file.to_path_buf(), Source::Main)];
        collect(&super::subagents::subagents_dir(session_file), &mut files)?;
        // A file shorter than what was read of it was rewritten, and what it
        // contributed can't be told apart: start over.
        for (path, _) in &files {
            let read = self.offsets.get(path).copied().unwrap_or(0);
            if read > 0 && std::fs::metadata(path)?.len() < read {
                *self = Ledger::default();
                break;
            }
        }
        for (path, source) in &files {
            self.read_new(path, *source)?;
        }
        Ok(self.usage)
    }

    /// Count the whole lines appended to `path` since the last read.
    fn read_new(&mut self, path: &Path, source: Source) -> std::io::Result<()> {
        let mut offset = self.offsets.get(path).copied().unwrap_or(0);
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() <= offset {
            return Ok(());
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            // A line still being written is left for the next read.
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.count_line(&String::from_utf8_lossy(&line), source);
            offset += n as u64;
            self.offsets.insert(path.to_path_buf(), offset);
        }
    }

    fn count_line(&mut self, line: &str, source: Source) {
        let spender = match source {
            Source::ModelCalls => return self.count_model_call(line),
            Source::Main => Spender::Main,
            Source::Subagent => Spender::Subagent,
        };
        // Cheap filter before parsing: most lines are tool results.
        if !line.contains("\"usage\"") {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if record.get("type").and_then(Value::as_str) != Some("assistant") {
            return;
        }
        let Some(message) = record.get("message") else {
            return;
        };
        let id = message
            .get("id")
            .or_else(|| record.get("requestId"))
            .or_else(|| record.get("uuid"));
        if let (Some(id), Some(usage)) = (id.and_then(Value::as_str), message.get("usage")) {
            self.count(id, spender, Usage::from_json(usage));
        }
    }

    /// A line of the model-call log: `sent` opens a call and says whose
    /// messages it was made from, and `came`, linked back to it through
    /// `parentUuid`, carries the usage.
    fn count_model_call(&mut self, line: &str) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let text = |k: &str| record.get(k).and_then(Value::as_str);
        let call = record
            .get("attachment")
            .filter(|a| a.get("type").and_then(Value::as_str) == Some("model_call"));
        let runs = call
            .and_then(|c| c.pointer("/sent/from/runs"))
            .and_then(Value::as_array);
        let spender = match runs {
            // The log's own lines are listed as agent `model-calls`; the
            // main agent's messages have no agent id.
            Some(runs) => {
                let by_subagent = runs
                    .iter()
                    .filter_map(|r| r.get("agentId").and_then(Value::as_str))
                    .any(|a| a != "model-calls");
                if by_subagent {
                    Spender::Subagent
                } else {
                    Spender::Main
                }
            }
            None => text("parentUuid")
                .and_then(|p| self.call_owners.get(p).copied())
                .unwrap_or(Spender::Main),
        };
        if let Some(uuid) = text("uuid") {
            self.call_owners.insert(uuid.to_string(), spender);
        }
        let Some(came) = call.and_then(|c| c.get("came")) else {
            return;
        };
        let id = came
            .get("requestId")
            .and_then(Value::as_str)
            .or_else(|| text("uuid"));
        if let (Some(id), Some(usage)) = (id, came.get("usage")) {
            self.count(id, spender, Usage::from_json(usage));
        }
    }

    /// Record response `id`. Seen before, only what it grew by is added,
    /// and it stays with whoever it was first counted for.
    fn count(&mut self, id: &str, spender: Spender, usage: Usage) {
        let (spender, before) = self
            .responses
            .get(id)
            .copied()
            .unwrap_or((spender, Usage::default()));
        let now = before.zip(usage, u64::max);
        let side = match spender {
            Spender::Main => &mut self.usage.main,
            Spender::Subagent => &mut self.usage.subagents,
        };
        *side = side.plus(now.zip(before, u64::saturating_sub));
        if now != before {
            self.responses.insert(id.to_string(), (spender, now));
        }
    }
}

/// What a file holds.
#[derive(Debug, Clone, Copy)]
enum Source {
    Main,
    Subagent,
    ModelCalls,
}

/// Add the transcripts and model-call logs under `dir`, at any depth, in a
/// stable order. A session that ran no subagents has no such directory.
fn collect(dir: &Path, out: &mut Vec<(PathBuf, Source)>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut entries = entries.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect(&path, out)?;
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "calls.jsonl.record" {
            out.push((path, Source::ModelCalls));
        } else if name.starts_with("agent-") && name.ends_with(".jsonl") {
            out.push((path, Source::Subagent));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn reply(id: &str, cache_read: u64, output: u64) -> String {
        let v = serde_json::json!({
            "type": "assistant",
            "message": {"id": id, "usage": {
                "input_tokens": 1,
                "cache_creation_input_tokens": 10,
                "cache_read_input_tokens": cache_read,
                "output_tokens": output,
            }},
        });
        format!("{v}\n")
    }

    fn append(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn session() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("sess.jsonl");
        let subs = super::super::subagents::subagents_dir(&file);
        (dir, file, subs)
    }

    #[test]
    fn counts_each_response_once_and_splits_out_subagents() {
        let (_dir, file, subs) = session();
        // One response over two lines, the later one further along.
        append(&file, &reply("m1", 100, 5));
        append(&file, &reply("m1", 100, 7));
        // A finished subagent, and one nested deeper.
        append(&subs.join("agent-a.jsonl"), &reply("s1", 1_000, 20));
        append(&subs.join("agent-a.meta.json"), r#"{"finished": true}"#);
        append(&subs.join("nested/agent-b.jsonl"), &reply("s2", 2_000, 30));
        // Copies of a parent's and a sibling's response aren't new spending.
        append(&subs.join("agent-c.jsonl"), &reply("m1", 100, 7));
        append(&subs.join("agent-c.jsonl"), &reply("s1", 1_000, 20));
        let got = scan(&file).unwrap();
        assert_eq!(
            got.main,
            Usage {
                input: 1,
                cache_write: 10,
                cache_read: 100,
                output: 7
            }
        );
        assert_eq!(
            got.subagents,
            Usage {
                input: 2,
                cache_write: 20,
                cache_read: 3_000,
                output: 50
            }
        );
        assert_eq!(got.combined().total(), 118 + 3_072);
    }

    #[test]
    fn later_scans_pick_up_only_whole_new_lines() {
        let (_dir, file, subs) = session();
        append(&file, &reply("m1", 100, 5));
        let first = scan(&file).unwrap();
        assert_eq!(scan(&file).unwrap(), first, "nothing new");
        // Half a line waits for its other half.
        let sub = subs.join("agent-a.jsonl");
        let line = reply("s1", 1_000, 20);
        let (a, b) = line.split_at(line.len() / 2);
        append(&sub, a);
        assert_eq!(scan(&file).unwrap(), first);
        append(&sub, b);
        let got = scan(&file).unwrap();
        assert_eq!(got.main, first.main);
        assert_eq!(got.subagents.total(), 1_031);
    }

    #[test]
    fn a_rewritten_transcript_is_counted_afresh() {
        let (_dir, file, subs) = session();
        append(&file, &reply("m1", 100, 5));
        append(&file, &reply("m2", 100, 5));
        append(&subs.join("agent-a.jsonl"), &reply("s1", 1_000, 20));
        scan(&file).unwrap();
        std::fs::write(&file, reply("m3", 7, 5)).unwrap();
        let got = scan(&file).unwrap();
        assert_eq!(got.main.cache_read, 7);
        assert_eq!(got.subagents.total(), 1_031);
    }

    /// Compactions are billed requests that no transcript records.
    #[test]
    fn compactions_count_toward_whoever_was_compacted() {
        let (_dir, file, subs) = session();
        append(&file, &reply("m1", 100, 5));
        let log = subs.join("model-calls/calls.jsonl.record");
        let call = |n: &str, parent: Option<&str>, agent: Option<&str>, read: u64| {
            let mut run = serde_json::json!({"count": 3});
            if let Some(a) = agent {
                run["agentId"] = a.into();
            }
            for v in [
                serde_json::json!({"uuid": format!("{n}-sent"), "parentUuid": parent,
                    "type": "attachment", "attachment": {"type": "model_call",
                    "sent": {"from": {"runs": [run, {"agentId": "model-calls"}]}}}}),
                serde_json::json!({"uuid": format!("{n}-user"),
                    "parentUuid": format!("{n}-sent"), "type": "user"}),
                serde_json::json!({"uuid": format!("{n}-came"),
                    "parentUuid": format!("{n}-user"), "type": "attachment",
                    "attachment": {"type": "model_call", "came": {
                        "requestId": format!("req-{n}"),
                        "usage": {"cache_read_input_tokens": read}}}}),
            ] {
                append(&log, &format!("{v}\n"));
            }
        };
        call("x", None, Some("a1"), 5_000);
        call("y", Some("x-came"), None, 300);
        let got = scan(&file).unwrap();
        assert_eq!(got.main.cache_read, 400);
        assert_eq!(got.subagents.cache_read, 5_000);
    }

    #[test]
    fn idle_ledgers_are_dropped_and_used_ones_kept() {
        let mut ledgers = HashMap::new();
        let start = Instant::now();
        let (old, used) = (Path::new("old.jsonl"), Path::new("used.jsonl"));
        checkout(&mut ledgers, old, start);
        let first = checkout(&mut ledgers, used, start);
        checkout(&mut ledgers, used, start + LEDGER_IDLE / 2);
        let again = checkout(&mut ledgers, used, start + LEDGER_IDLE);
        assert!(Arc::ptr_eq(&first, &again), "still in use");
        assert!(!ledgers.contains_key(old));
    }

    #[test]
    fn a_missing_session_is_an_error() {
        let (_dir, file, _) = session();
        assert!(scan(&file).is_err());
    }
}
