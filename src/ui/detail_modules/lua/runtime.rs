//! One user module's Lua state: loading the file into a sandboxed VM,
//! the `wsx` API, the time budget, and calling `render`.
//!
//! A [`Runtime`] is not `Send` (it owns a `Lua`); it is created and used
//! on the module's worker thread only.

use super::context::Snapshot;
use super::spans::{Rendered, parse_rendered};
use mlua::{Function, HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Lua time the file's top-level chunk may take. It should only build
/// and return a table.
const LOAD_BUDGET: Duration = Duration::from_millis(500);
/// Lua time one `render` or action may take, not counting `wsx.exec`
/// waits.
pub const RENDER_BUDGET: Duration = Duration::from_secs(2);
/// Most `wsx.create_workspace` calls one action may make.
pub const MAX_CREATES: usize = 10;
/// Keys a module can't bind: they move the cursor.
const RESERVED_KEYS: [char; 4] = ['j', 'k', 'g', 'G'];
/// How often (in VM instructions) the budget is checked.
const HOOK_EVERY: u32 = 10_000;

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const MIN_INTERVAL: Duration = Duration::from_secs(1);
const MAX_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Most memory one module's Lua state may allocate.
const MEMORY_LIMIT: usize = 64 << 20;
/// Largest module file loaded.
pub const MAX_SOURCE: u64 = 1 << 20;

const DEFAULT_EXEC_TIMEOUT: f64 = 5.0;
const MAX_EXEC_TIMEOUT: f64 = 30.0;
/// Most bytes kept from each of a command's stdout and stderr.
const MAX_OUTPUT: u64 = 1 << 20;
/// Largest file `wsx.read_file` reads.
const MAX_READ: u64 = 4 << 20;

pub const API_VERSION: i64 = 1;

/// What the module file declared about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDef {
    pub title: Option<String>,
    pub description: String,
    pub interval: Duration,
    /// The module's actions: Enter first, then by key.
    pub actions: Vec<ActionDef>,
    /// Which bars the module renders in: `scope = "workspace"` (the
    /// default), `"repo"` or `"both"`.
    pub scope: crate::ui::detail_modules::ModuleScope,
}

/// The key that triggers a module action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionKey {
    Enter,
    Char(char),
}

impl ActionKey {
    /// Parse an `actions` table key: `enter`, or one character that
    /// isn't reserved for navigation.
    fn parse(s: &str) -> Result<Self, String> {
        if s == "enter" {
            return Ok(Self::Enter);
        }
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if RESERVED_KEYS.contains(&c) => Err(format!(
                "action key `{s}` is reserved for moving through the list"
            )),
            (Some(c), None) if !c.is_control() && !c.is_whitespace() => Ok(Self::Char(c)),
            _ => Err(format!(
                "action key `{s}` must be `enter` or a single character"
            )),
        }
    }

    /// How the key is shown in the module's title row.
    pub fn label(self) -> String {
        match self {
            Self::Enter => "⏎".to_string(),
            Self::Char(c) => c.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDef {
    pub key: ActionKey,
    pub label: String,
}

/// A `wsx.create_workspace` call, for the dashboard to carry out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateRequest {
    /// Repo name; `None` means the repo the module rendered for.
    pub repo: Option<String>,
    pub name: Option<String>,
    pub tags: Vec<String>,
    pub prompt: Option<String>,
}

/// Something an action asked the dashboard to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleRequest {
    /// `wsx.create_workspace`.
    Create(CreateRequest),
    /// `wsx.open_workspace`: select a workspace and attach to it. `repo`
    /// `None` means the repo the module rendered for.
    Open { repo: Option<String>, name: String },
}

pub struct Runtime {
    lua: Lua,
    render: Function,
    actions: Vec<(ActionKey, Function)>,
    /// `wsx.create_workspace` calls made by the running action; `None`
    /// outside actions, which is what keeps the call out of `render`.
    outbox: Rc<RefCell<Option<Vec<ModuleRequest>>>>,
    /// The worktree of the workspace being rendered; `None` while the
    /// file loads, which is what keeps `wsx.exec` out of load time.
    cwd: Rc<RefCell<Option<PathBuf>>>,
    deadline: Rc<Cell<Option<Instant>>>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime").finish_non_exhaustive()
    }
}

fn lua_err(msg: impl Into<String>) -> mlua::Error {
    mlua::Error::RuntimeError(msg.into())
}

/// Format a Lua error for display: the message without mlua's
/// traceback noise, on one line.
fn describe(e: &mlua::Error) -> String {
    let msg = match e {
        mlua::Error::CallbackError { cause, .. } => return describe(cause),
        mlua::Error::RuntimeError(m) | mlua::Error::SyntaxError { message: m, .. } => m.clone(),
        other => other.to_string(),
    };
    let first = msg.lines().next().unwrap_or("").trim();
    first
        .strip_prefix("runtime error: ")
        .unwrap_or(first)
        .to_string()
}

impl Runtime {
    /// Load module `name` from `source`. The chunk must return a table
    /// with a `render` function.
    pub fn load(name: &str, source: &str) -> Result<(ModuleDef, Runtime), String> {
        let cwd = Rc::new(RefCell::new(None));
        let deadline = Rc::new(Cell::new(None));
        let outbox = Rc::new(RefCell::new(None));
        let lua =
            sandbox(cwd.clone(), deadline.clone(), outbox.clone()).map_err(|e| describe(&e))?;

        // The budget covers reading the returned table too: a metatable
        // `__index` can run arbitrary Lua.
        deadline.set(Some(Instant::now() + LOAD_BUDGET));
        let read = read_module(&lua, name, source);
        deadline.set(None);
        let (def, render, actions) = read?;
        Ok((
            def,
            Runtime {
                lua,
                render,
                actions,
                outbox,
                cwd,
                deadline,
            },
        ))
    }

    /// Run the action bound to `key` on the line with id `id`, with the
    /// `ctx` of `snap`. Returns the `wsx.create_workspace` and
    /// `wsx.open_workspace` requests it made; an action that fails returns
    /// none of them.
    pub fn run_action(
        &self,
        snap: &Snapshot,
        key: ActionKey,
        id: &str,
    ) -> Result<Vec<ModuleRequest>, String> {
        let Some((_, f)) = self.actions.iter().find(|(k, _)| *k == key) else {
            return Err(format!("the module has no `{}` action", key.label()));
        };
        let ctx = snap.to_lua(&self.lua).map_err(|e| describe(&e))?;
        *self.cwd.borrow_mut() = Some(snap.cwd().to_path_buf());
        *self.outbox.borrow_mut() = Some(Vec::new());
        self.deadline.set(Some(Instant::now() + RENDER_BUDGET));
        let ret = f.call::<Value>((ctx, id));
        self.deadline.set(None);
        *self.cwd.borrow_mut() = None;
        let requests = self.outbox.borrow_mut().take().unwrap_or_default();
        let _ = self.lua.gc_collect();
        ret.map_err(|e| describe(&e))?;
        Ok(requests)
    }

    /// Call `render(ctx, width)` and parse what it returns.
    pub fn render(&self, snap: &Snapshot, width: u16) -> Result<Rendered, String> {
        let ctx = snap.to_lua(&self.lua).map_err(|e| describe(&e))?;
        *self.cwd.borrow_mut() = Some(snap.cwd().to_path_buf());
        self.deadline.set(Some(Instant::now() + RENDER_BUDGET));
        let ret = self.render.call::<Value>((ctx, width));
        // Parse inside the budget: reading the returned tables can run
        // metamethods.
        let body = ret
            .map_err(|e| describe(&e))
            .and_then(|v| parse_rendered(v).map_err(|e| describe_parse(&e)));
        self.deadline.set(None);
        *self.cwd.borrow_mut() = None;
        // Free the snapshot tables now rather than whenever the GC gets
        // to them; renders are seconds apart, so this is cheap.
        let _ = self.lua.gc_collect();
        body
    }
}

/// `parse_rendered` errors may wrap a Lua error (the budget hook firing in
/// a metamethod); show those the way other Lua errors are shown.
fn describe_parse(e: &str) -> String {
    e.lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches("runtime error: ")
        .to_string()
}

type Actions = Vec<(ActionKey, Function)>;

fn read_module(
    lua: &Lua,
    name: &str,
    source: &str,
) -> Result<(ModuleDef, Function, Actions), String> {
    let ret = lua
        .load(source)
        .set_name(format!("@{name}.lua"))
        .eval::<Value>();
    let module = match ret.map_err(|e| describe(&e))? {
        Value::Table(t) => t,
        other => {
            return Err(format!(
                "the file must return a table, got {}",
                other.type_name()
            ));
        }
    };
    let render = match module.get::<Value>("render").map_err(|e| describe(&e))? {
        Value::Function(f) => f,
        Value::Nil => return Err("the module table has no `render` function".into()),
        other => {
            return Err(format!(
                "`render` must be a function, got {}",
                other.type_name()
            ));
        }
    };
    let actions = read_actions(&module)?;
    let def = ModuleDef {
        actions: actions
            .iter()
            .map(|(key, label, _)| ActionDef {
                key: *key,
                label: label.clone(),
            })
            .collect(),
        title: opt_string(&module, "title")?,
        scope: read_scope(&module)?,
        description: opt_string(&module, "description")?.unwrap_or_default(),
        interval: match module.get::<Value>("interval").map_err(|e| describe(&e))? {
            Value::Nil => DEFAULT_INTERVAL,
            Value::Integer(n) => interval_from_secs(n as f64),
            Value::Number(n) if n.is_finite() => interval_from_secs(n),
            other => {
                return Err(format!(
                    "`interval` must be a number of seconds, got {}",
                    other.type_name()
                ));
            }
        },
    };
    let actions = actions.into_iter().map(|(k, _, f)| (k, f)).collect();
    Ok((def, render, actions))
}

/// Read the optional `scope`: which bars the module renders in.
fn read_scope(module: &Table) -> Result<crate::ui::detail_modules::ModuleScope, String> {
    use crate::ui::detail_modules::ModuleScope;
    match opt_string(module, "scope")?.as_deref() {
        None | Some("workspace") => Ok(ModuleScope::Workspace),
        Some("repo") => Ok(ModuleScope::Repo),
        Some("both") => Ok(ModuleScope::Both),
        Some(other) => Err(format!(
            "`scope` must be \"workspace\", \"repo\" or \"both\", got \"{other}\""
        )),
    }
}

/// Read the optional `actions` table: key → function, or key →
/// `{ label = ..., run = function }`. Sorted Enter first, then by key.
fn read_actions(module: &Table) -> Result<Vec<(ActionKey, String, Function)>, String> {
    let table = match module.get::<Value>("actions").map_err(|e| describe(&e))? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(format!(
                "`actions` must be a table, got {}",
                other.type_name()
            ));
        }
    };
    let mut out = Vec::new();
    for pair in table.pairs::<Value, Value>() {
        let (k, v) = pair.map_err(|e| describe(&e))?;
        let name = match &k {
            Value::String(s) => s.to_string_lossy(),
            other => {
                return Err(format!(
                    "`actions` keys must be key names, got {}",
                    other.type_name()
                ));
            }
        };
        let key = ActionKey::parse(&name)?;
        let (label, run) = match v {
            Value::Function(f) => (name.clone(), f),
            Value::Table(t) => {
                let run = match t.get::<Value>("run").map_err(|e| describe(&e))? {
                    Value::Function(f) => f,
                    other => {
                        return Err(format!(
                            "action `{name}` needs a `run` function, got {}",
                            other.type_name()
                        ));
                    }
                };
                let label = opt_string(&t, "label")
                    .map_err(|e| format!("action `{name}`: {e}"))?
                    .unwrap_or_else(|| name.clone());
                (super::spans::clean(&label), run)
            }
            other => {
                return Err(format!(
                    "action `{name}` must be a function or a table, got {}",
                    other.type_name()
                ));
            }
        };
        out.push((key, label, run));
    }
    out.sort_by_key(|(k, _, _)| *k);
    Ok(out)
}

/// Read `wsx.create_workspace`'s options table.
fn create_request(opts: &Table) -> mlua::Result<CreateRequest> {
    let string = |key: &str| -> mlua::Result<Option<String>> {
        match opts.get::<Value>(key)? {
            Value::Nil => Ok(None),
            Value::String(s) => Ok(Some(s.to_string_lossy())),
            other => Err(lua_err(format!(
                "wsx.create_workspace: `{key}` must be a string, got {}",
                other.type_name()
            ))),
        }
    };
    let tags = match opts.get::<Value>("tags")? {
        Value::Nil => Vec::new(),
        Value::Table(t) => t
            .sequence_values::<String>()
            .collect::<mlua::Result<_>>()
            .map_err(|_| lua_err("wsx.create_workspace: `tags` must be a list of strings"))?,
        other => {
            return Err(lua_err(format!(
                "wsx.create_workspace: `tags` must be a list, got {}",
                other.type_name()
            )));
        }
    };
    Ok(CreateRequest {
        repo: string("repo")?,
        name: string("name")?,
        tags,
        prompt: string("prompt")?,
    })
}

/// Read `wsx.open_workspace`'s options table.
fn open_request(opts: &Table) -> mlua::Result<ModuleRequest> {
    let string = |key: &str| -> mlua::Result<Option<String>> {
        match opts.get::<Value>(key)? {
            Value::Nil => Ok(None),
            Value::String(s) => Ok(Some(s.to_string_lossy())),
            other => Err(lua_err(format!(
                "wsx.open_workspace: `{key}` must be a string, got {}",
                other.type_name()
            ))),
        }
    };
    let name = string("name")?
        .filter(|n| !n.trim().is_empty())
        .ok_or_else(|| lua_err("wsx.open_workspace: `name` is required"))?;
    Ok(ModuleRequest::Open {
        repo: string("repo")?,
        name: name.trim().to_string(),
    })
}

/// Clamp a module's `interval` into `[MIN_INTERVAL, MAX_INTERVAL]`.
/// `secs` must be finite.
fn interval_from_secs(secs: f64) -> Duration {
    Duration::from_secs_f64(secs.clamp(MIN_INTERVAL.as_secs_f64(), MAX_INTERVAL.as_secs_f64()))
}

fn opt_string(t: &Table, key: &str) -> Result<Option<String>, String> {
    match t.get::<Value>(key).map_err(|e| describe(&e))? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_string_lossy())),
        other => Err(format!(
            "`{key}` must be a string, got {}",
            other.type_name()
        )),
    }
}

/// A Lua VM with only the safe libraries, a cut-down `os`, the `wsx`
/// API, and the time-budget hook.
fn sandbox(
    cwd: Rc<RefCell<Option<PathBuf>>>,
    deadline: Rc<Cell<Option<Instant>>>,
    outbox: Rc<RefCell<Option<Vec<ModuleRequest>>>>,
) -> mlua::Result<Lua> {
    let libs = StdLib::STRING
        | StdLib::TABLE
        | StdLib::MATH
        | StdLib::UTF8
        | StdLib::COROUTINE
        | StdLib::OS;
    let lua = Lua::new_with(libs, LuaOptions::default())?;
    lua.set_memory_limit(MEMORY_LIMIT)?;
    let g = lua.globals();

    // `load`/`dofile`/`loadfile` would let a module run code outside
    // the checks below; `print` would write onto the TUI's terminal.
    for name in ["load", "loadfile", "dofile", "print"] {
        g.set(name, Value::Nil)?;
    }
    let full_os: Table = g.get("os")?;
    let os = lua.create_table()?;
    for name in ["time", "date", "clock", "getenv", "difftime"] {
        os.set(name, full_os.get::<Value>(name)?)?;
    }
    g.set("os", os)?;

    let wsx = lua.create_table()?;
    wsx.set("api_version", API_VERSION)?;
    wsx.set(
        "log",
        lua.create_function(|_, msg: String| {
            tracing::info!(target: "wsx::lua", "{msg}");
            Ok(())
        })?,
    )?;
    g.set("print", wsx.get::<Function>("log")?)?;

    let exec_cwd = cwd.clone();
    let exec_deadline = deadline.clone();
    wsx.set(
        "exec",
        lua.create_function(move |lua, (argv, opts): (Table, Option<Table>)| {
            let Some(worktree) = exec_cwd.borrow().clone() else {
                return Err(lua_err(
                    "wsx.exec is only available inside render or an action",
                ));
            };
            let argv: Vec<String> = argv
                .sequence_values::<String>()
                .collect::<mlua::Result<_>>()
                .map_err(|_| lua_err("wsx.exec: argv must be a list of strings"))?;
            if argv.is_empty() {
                return Err(lua_err("wsx.exec: argv is empty"));
            }
            let mut dir = worktree;
            let mut timeout = DEFAULT_EXEC_TIMEOUT;
            if let Some(o) = opts {
                if let Some(c) = o.get::<Option<String>>("cwd")? {
                    dir = dir.join(c);
                }
                if let Some(t) = o.get::<Option<f64>>("timeout")? {
                    timeout = t;
                }
            }
            if !timeout.is_finite() {
                timeout = DEFAULT_EXEC_TIMEOUT;
            }
            let timeout = Duration::from_secs_f64(timeout.clamp(0.1, MAX_EXEC_TIMEOUT));
            let started = Instant::now();
            let out = run_command(&argv, &dir, timeout)
                .map_err(|e| lua_err(format!("wsx.exec: can't run `{}`: {e}", argv[0])))?;
            // Waiting on the program isn't Lua time: push the budget out.
            if let Some(d) = exec_deadline.get() {
                exec_deadline.set(Some(d + started.elapsed()));
            }
            let t = lua.create_table()?;
            t.set("code", out.code)?;
            t.set("stdout", lua.create_string(&out.stdout)?)?;
            t.set("stderr", lua.create_string(&out.stderr)?)?;
            t.set("timed_out", out.timed_out)?;
            Ok(t)
        })?,
    )?;

    let open_outbox = outbox.clone();
    wsx.set(
        "create_workspace",
        lua.create_function(move |_, opts: Table| {
            let req = create_request(&opts)?;
            let mut outbox = outbox.borrow_mut();
            let Some(queued) = outbox.as_mut() else {
                return Err(lua_err(
                    "wsx.create_workspace is only available inside an action",
                ));
            };
            let creates = queued
                .iter()
                .filter(|r| matches!(r, ModuleRequest::Create(_)))
                .count();
            if creates >= MAX_CREATES {
                return Err(lua_err(format!(
                    "wsx.create_workspace: at most {MAX_CREATES} workspaces per action"
                )));
            }
            queued.push(ModuleRequest::Create(req));
            Ok(())
        })?,
    )?;

    wsx.set(
        "open_workspace",
        lua.create_function(move |_, opts: Table| {
            let req = open_request(&opts)?;
            let mut outbox = open_outbox.borrow_mut();
            let Some(queued) = outbox.as_mut() else {
                return Err(lua_err(
                    "wsx.open_workspace is only available inside an action",
                ));
            };
            if queued
                .iter()
                .any(|r| matches!(r, ModuleRequest::Open { .. }))
            {
                return Err(lua_err("wsx.open_workspace: one workspace per action"));
            }
            queued.push(req);
            Ok(())
        })?,
    )?;

    let read_cwd = cwd;
    wsx.set(
        "read_file",
        lua.create_function(move |lua, path: String| {
            let path = PathBuf::from(path);
            let path = if path.is_absolute() {
                path
            } else if let Some(wt) = read_cwd.borrow().as_ref() {
                wt.join(path)
            } else {
                return Err(lua_err(
                    "wsx.read_file: a relative path needs a workspace (call it inside render or an action)",
                ));
            };
            // Only regular files: a FIFO or device could block forever,
            // and no instruction hook can interrupt a native read.
            let read = std::fs::metadata(&path).and_then(|m| {
                if m.is_file() {
                    std::fs::File::open(&path)
                } else {
                    Err(std::io::Error::other("not a regular file"))
                }
            });
            let read = read.and_then(|f| {
                let mut buf = Vec::new();
                f.take(MAX_READ).read_to_end(&mut buf)?;
                Ok(buf)
            });
            match read {
                Ok(bytes) => Ok((Value::String(lua.create_string(&bytes)?), Value::Nil)),
                Err(e) => Ok((Value::Nil, Value::String(lua.create_string(e.to_string())?))),
            }
        })?,
    )?;
    g.set("wsx", wsx)?;

    lua.set_hook(
        HookTriggers::new().every_nth_instruction(HOOK_EVERY),
        move |_, _| match deadline.get() {
            Some(d) if Instant::now() > d => Err(lua_err("module ran too long and was stopped")),
            _ => Ok(VmState::Continue),
        },
    )?;
    Ok(lua)
}

#[derive(Debug, Default)]
pub struct ExecOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

/// How long to keep collecting output after killing a program.
const KILL_GRACE: Duration = Duration::from_millis(200);

/// Run `argv` (no shell) in `dir` and return within about `timeout`.
///
/// On unix the program gets its own process group. When the deadline
/// passes, whether the program itself is still running or it exited but
/// left background processes holding its output pipes, the whole group
/// is killed, and output is collected for a short grace period at most.
/// Processes that moved to another group can keep a pipe open; the
/// readers for those are abandoned rather than waited on.
pub fn run_command(argv: &[String], dir: &Path, timeout: Duration) -> std::io::Result<ExecOutput> {
    use std::sync::{Arc, Mutex, mpsc};

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let started = Instant::now();
    let deadline = started + timeout;
    let mut child = cmd.spawn()?;

    let (done_tx, done_rx) = mpsc::channel::<()>();
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = buf.clone();
        let done = done_tx.clone();
        std::thread::spawn(move || {
            if let Some(mut p) = pipe {
                let mut chunk = [0u8; 8192];
                loop {
                    match p.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut b = sink.lock().unwrap_or_else(|e| e.into_inner());
                            // Past the cap, keep reading (so the program
                            // isn't blocked on a full pipe) but drop it.
                            let room = (MAX_OUTPUT as usize).saturating_sub(b.len());
                            b.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
            let _ = done.send(());
        });
        buf
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    drop(done_tx);

    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if Instant::now() >= deadline {
            timed_out = true;
            kill(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Wait for both pipes to close, but never past the deadline (plus a
    // grace period once something has been killed).
    let mut until = if timed_out {
        Instant::now() + KILL_GRACE
    } else {
        deadline
    };
    let mut closed = 0;
    while closed < 2 {
        match done_rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(()) => closed += 1,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if !timed_out => {
                // The program exited but something it started still
                // holds the pipes.
                timed_out = true;
                kill(&mut child);
                until = Instant::now() + KILL_GRACE;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => break,
        }
    }
    let take =
        |b: &Arc<Mutex<Vec<u8>>>| std::mem::take(&mut *b.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(ExecOutput {
        code: status.and_then(|s| s.code()),
        stdout: take(&out),
        stderr: take(&err),
        timed_out,
    })
}

fn kill(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // SAFETY: plain syscall; the group id is the child's pid because
        // it was spawned with `process_group(0)`.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::detail_modules::tests_helpers::stub_context;

    fn snap_in(dir: &Path) -> Snapshot {
        let mut s = super::super::context::WorkspaceSnapshot::from_ctx(&stub_context());
        s.worktree = dir.to_path_buf();
        Snapshot::Workspace(s)
    }

    fn texts(r: &Rendered) -> Vec<String> {
        r.body
            .iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn scope_defaults_to_workspace_and_is_checked() {
        use crate::ui::detail_modules::ModuleScope;
        let load = |scope: &str| {
            Runtime::load(
                "m",
                &format!("return {{ {scope} render = function() return {{}} end }}"),
            )
            .map(|(def, _)| def.scope)
        };
        assert_eq!(load(""), Ok(ModuleScope::Workspace));
        assert_eq!(load("scope = 'workspace',"), Ok(ModuleScope::Workspace));
        assert_eq!(load("scope = 'repo',"), Ok(ModuleScope::Repo));
        assert_eq!(load("scope = 'both',"), Ok(ModuleScope::Both));
        let err = load("scope = 'repos',").unwrap_err();
        assert!(err.contains("`scope` must be"), "{err}");
    }

    #[test]
    fn a_repo_snapshot_runs_commands_in_the_repo_checkout() {
        use super::super::context::RepoSnapshot;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "x").unwrap();
        let (_, rt) = Runtime::load(
            "m",
            r#"return { scope = "repo", render = function(ctx)
                local r = wsx.exec({"ls"})
                return { ctx.kind .. " " .. ctx.repo.name .. " " .. r.stdout:gsub("%s+$", "") }
            end }"#,
        )
        .unwrap();
        let snap = Snapshot::Repo(RepoSnapshot {
            repo_name: "demo".into(),
            repo_path: dir.path().to_path_buf(),
            base_branch: None,
            workspaces: Vec::new(),
        });
        assert_eq!(
            texts(&rt.render(&snap, 40).unwrap()),
            vec!["repo demo marker.txt"]
        );
    }

    #[test]
    fn loads_a_module_and_renders_it() {
        let (def, rt) = Runtime::load(
            "hello",
            r#"return {
                title = "HELLO", description = "says hi", interval = 0.2,
                render = function(ctx, width)
                    return { "hi " .. ctx.workspace.name .. " " .. width }
                end,
            }"#,
        )
        .unwrap();
        assert_eq!(def.title.as_deref(), Some("HELLO"));
        assert_eq!(def.description, "says hi");
        assert_eq!(def.interval, MIN_INTERVAL);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 30).unwrap()),
            vec!["hi ws 30"]
        );
    }

    #[test]
    fn load_errors_are_described() {
        let e = Runtime::load("bad", "return {").unwrap_err();
        assert!(e.contains("bad.lua"), "{e}");
        let e = Runtime::load("bad", "return 1").unwrap_err();
        assert!(e.contains("must return a table"), "{e}");
        let e = Runtime::load("bad", "return {}").unwrap_err();
        assert!(e.contains("no `render`"), "{e}");
        let e = Runtime::load("bad", "return { render = 1 }").unwrap_err();
        assert!(e.contains("must be a function"), "{e}");
        let e =
            Runtime::load("bad", "return { render = function() end, interval = 'x' }").unwrap_err();
        assert!(e.contains("interval"), "{e}");
    }

    #[test]
    fn unsafe_globals_are_gone() {
        let (_, rt) = Runtime::load(
            "probe",
            r#"return { render = function()
                return { tostring(io) .. tostring(load) .. tostring(require)
                    .. tostring(os.execute) .. tostring(os.exit) .. tostring(dofile)
                    .. " " .. type(os.time) }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["nilnilnilnilnilnil function"]
        );
    }

    #[test]
    fn a_runaway_load_is_stopped() {
        let started = Instant::now();
        let e = Runtime::load("loop", "while true do end").unwrap_err();
        assert!(e.contains("too long"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_runaway_render_is_stopped_and_the_module_recovers() {
        let (_, rt) = Runtime::load(
            "loop",
            r#"local n = 0
            return { render = function()
                n = n + 1
                if n == 1 then while true do end end
                return { "ok" }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let e = rt.render(&snap_in(dir.path()), 10).unwrap_err();
        assert!(e.contains("too long"), "{e}");
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["ok"]
        );
    }

    #[test]
    fn exec_runs_in_the_worktree_and_only_inside_render() {
        let e = Runtime::load("x", "wsx.exec({ 'true' }) return {}").unwrap_err();
        assert!(e.contains("only available inside render"), "{e}");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "here").unwrap();
        let (_, rt) = Runtime::load(
            "x",
            r#"return { render = function()
                local r = wsx.exec({ "ls" })
                local f = wsx.read_file("marker.txt")
                local _, err = wsx.read_file("missing.txt")
                return { r.stdout:gsub("%s+$", ""), tostring(r.code), f, tostring(err ~= nil) }
            end }"#,
        )
        .unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["marker.txt", "0", "here", "true"]
        );
    }

    #[test]
    fn exec_of_a_missing_program_is_a_lua_error() {
        let (_, rt) = Runtime::load(
            "x",
            r#"return { render = function()
                local ok, err = pcall(wsx.exec, { "wsx-no-such-program-xyz" })
                return { tostring(ok), tostring(err):find("can't run") and "described" or err }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["false", "described"]
        );
    }

    const ACTIONS: &str = r#"
        local seen = {}
        return {
            render = function(ctx) return { { id = "t1", "one" }, "note" } end,
            actions = {
                enter = { label = "start", run = function(ctx, id)
                    wsx.create_workspace({
                        name = "cs-" .. id, tags = { "support" },
                        prompt = "look at " .. id .. " in " .. ctx.repo.name,
                    })
                end },
                o = function(ctx, id) seen[#seen + 1] = id end,
                x = function() wsx.create_workspace({ name = "half" }) error("boom") end,
            },
        }"#;

    #[test]
    fn actions_load_sorted_with_labels() {
        let (def, _) = Runtime::load("acts", ACTIONS).unwrap();
        let keys: Vec<_> = def
            .actions
            .iter()
            .map(|a| (a.key, a.label.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                (ActionKey::Enter, "start"),
                (ActionKey::Char('o'), "o"),
                (ActionKey::Char('x'), "x"),
            ]
        );
    }

    #[test]
    fn an_action_queues_create_requests() {
        let (_, rt) = Runtime::load("acts", ACTIONS).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let reqs = rt
            .run_action(&snap_in(dir.path()), ActionKey::Enter, "t1")
            .unwrap();
        assert_eq!(
            reqs,
            vec![ModuleRequest::Create(CreateRequest {
                repo: None,
                name: Some("cs-t1".into()),
                tags: vec!["support".into()],
                prompt: Some("look at t1 in demo".into()),
            })]
        );
        assert!(
            rt.run_action(&snap_in(dir.path()), ActionKey::Char('o'), "t1")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_failed_action_drops_its_requests() {
        let (_, rt) = Runtime::load("acts", ACTIONS).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let e = rt
            .run_action(&snap_in(dir.path()), ActionKey::Char('x'), "t1")
            .unwrap_err();
        assert!(e.contains("boom"), "{e}");
        // The next action starts with an empty outbox.
        assert_eq!(
            rt.run_action(&snap_in(dir.path()), ActionKey::Enter, "t1")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn create_workspace_is_refused_outside_actions() {
        let (_, rt) = Runtime::load(
            "r",
            r#"return { render = function()
                local ok, e = pcall(wsx.create_workspace, { name = "x" })
                return { tostring(ok), tostring(e) }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = texts(&rt.render(&snap_in(dir.path()), 80).unwrap());
        assert_eq!(out[0], "false");
        assert!(
            out[1].contains("only available inside an action"),
            "{}",
            out[1]
        );
        let e = Runtime::load(
            "top",
            "wsx.create_workspace({}) return { render = function() end }",
        )
        .unwrap_err();
        assert!(e.contains("only available inside an action"), "{e}");
    }

    #[test]
    fn creates_per_action_are_capped() {
        let (_, rt) = Runtime::load(
            "many",
            r#"return { render = function() end, actions = { enter = function()
                for i = 1, 20 do wsx.create_workspace({ name = "w" .. i }) end
            end } }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let e = rt
            .run_action(&snap_in(dir.path()), ActionKey::Enter, "x")
            .unwrap_err();
        assert!(e.contains("at most"), "{e}");
    }

    #[test]
    fn an_action_queues_one_open_request() {
        let (_, rt) = Runtime::load(
            "open",
            r#"return { render = function() end, actions = {
                enter = function(ctx, id) wsx.open_workspace({ name = " pr-" .. id .. " " }) end,
                r = function() wsx.open_workspace({ name = "a", repo = "other" }) end,
                t = function() wsx.open_workspace({ name = "a" }) wsx.open_workspace({ name = "b" }) end,
                n = function() wsx.open_workspace({}) end,
            } }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let run = |k| rt.run_action(&snap_in(dir.path()), k, "12");
        assert_eq!(
            run(ActionKey::Enter).unwrap(),
            vec![ModuleRequest::Open {
                repo: None,
                name: "pr-12".into()
            }]
        );
        assert_eq!(
            run(ActionKey::Char('r')).unwrap(),
            vec![ModuleRequest::Open {
                repo: Some("other".into()),
                name: "a".into()
            }]
        );
        assert!(
            run(ActionKey::Char('t'))
                .unwrap_err()
                .contains("one workspace per action")
        );
        assert!(
            run(ActionKey::Char('n'))
                .unwrap_err()
                .contains("`name` is required")
        );
        // An action that fails after queueing an open drops it.
        let (_, failing) = Runtime::load(
            "open_err",
            r#"return { render = function() end, actions = {
                enter = function() wsx.open_workspace({ name = "a" }) error("boom") end,
            } }"#,
        )
        .unwrap();
        assert!(
            failing
                .run_action(&snap_in(dir.path()), ActionKey::Enter, "1")
                .unwrap_err()
                .contains("boom")
        );
    }

    #[test]
    fn open_workspace_is_refused_outside_actions() {
        let (_, rt) = Runtime::load(
            "r",
            r#"return { render = function()
                local ok, e = pcall(wsx.open_workspace, { name = "x" })
                return { tostring(ok), tostring(e) }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = texts(&rt.render(&snap_in(dir.path()), 80).unwrap());
        assert_eq!(out[0], "false");
        assert!(
            out[1].contains("only available inside an action"),
            "{}",
            out[1]
        );
    }

    #[test]
    fn bad_action_tables_fail_to_load() {
        for (src, want) in [
            ("actions = 3", "`actions` must be a table"),
            ("actions = { j = function() end }", "reserved"),
            ("actions = { space = function() end }", "single character"),
            ("actions = { [1] = function() end }", "key names"),
            (
                "actions = { enter = { label = 'x' } }",
                "needs a `run` function",
            ),
            ("actions = { enter = 'nope' }", "function or a table"),
        ] {
            let e = Runtime::load(
                "bad",
                &format!("return {{ render = function() end, {src} }}"),
            )
            .unwrap_err();
            assert!(e.contains(want), "{src}: {e}");
        }
    }

    #[test]
    fn a_runaway_action_is_stopped() {
        let (_, rt) = Runtime::load(
            "spin",
            "return { render = function() end, actions = { enter = function() while true do end end } }",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let e = rt
            .run_action(&snap_in(dir.path()), ActionKey::Enter, "x")
            .unwrap_err();
        assert!(e.contains("ran too long"), "{e}");
    }

    #[test]
    fn the_shipped_examples_load() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/examples/modules");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let source = std::fs::read_to_string(&path).unwrap();
            let name = path.file_stem().unwrap().to_string_lossy();
            let (def, _) =
                Runtime::load(&name, &source).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(!def.description.is_empty(), "{name} has no description");
            seen += 1;
        }
        assert!(seen >= 2);
    }

    #[test]
    fn the_repo_overview_example_renders_a_repo() {
        use super::super::context::{RepoSnapshot, RepoWorkspaceSnapshot};
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let source =
            std::fs::read_to_string(root.join("docs/examples/modules/repo_overview.lua")).unwrap();
        let (def, rt) = Runtime::load("repo_overview", &source).unwrap();
        assert_eq!(def.scope, crate::ui::detail_modules::ModuleScope::Repo);
        let snap = Snapshot::Repo(RepoSnapshot {
            repo_name: "wsx".into(),
            repo_path: root.to_path_buf(),
            base_branch: Some("main".into()),
            workspaces: vec![RepoWorkspaceSnapshot {
                name: "fix-login".into(),
                branch: "b/fix-login".into(),
                worktree: root.to_path_buf(),
                status: "question",
                pr_number: Some(12),
                pr_state: Some("open"),
                ago_secs: None,
            }],
        });
        let rendered = rt.render(&snap, 60).unwrap();
        let out = texts(&rendered);
        assert!(
            out.iter()
                .any(|l| l.contains("fix-login") && l.contains("#12 open")),
            "{out:?}"
        );
        assert_eq!(rendered.ids.len(), 1);
    }

    #[test]
    fn the_todos_example_renders_this_repo() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/examples/modules/todos.lua");
        let (_, rt) = Runtime::load("todos", &std::fs::read_to_string(path).unwrap()).unwrap();
        let body = rt
            .render(&snap_in(Path::new(env!("CARGO_MANIFEST_DIR"))), 40)
            .unwrap();
        assert!(!body.body.is_empty());
        assert!(
            texts(&body).iter().all(|l| l.chars().count() <= 40),
            "{body:?}"
        );
    }

    #[test]
    fn metamethods_count_against_the_budget() {
        let started = Instant::now();
        let e = Runtime::load(
            "meta",
            "return setmetatable({}, { __index = function() while true do end end })",
        )
        .unwrap_err();
        assert!(e.contains("too long"), "{e}");

        let (_, rt) = Runtime::load(
            "meta",
            r#"return { render = function()
                local loop = { __index = function() while true do end end }
                return { setmetatable({}, loop) }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let e = rt.render(&snap_in(dir.path()), 10).unwrap_err();
        assert!(e.contains("too long"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn extreme_numbers_are_clamped_not_panics() {
        let (def, _) = Runtime::load(
            "n",
            "return { interval = 1e300, render = function() return {} end }",
        )
        .unwrap();
        assert_eq!(def.interval, MAX_INTERVAL);
        let (def, _) = Runtime::load(
            "n",
            "return { interval = -5, render = function() return {} end }",
        )
        .unwrap();
        assert_eq!(def.interval, MIN_INTERVAL);
        let e = Runtime::load(
            "n",
            "return { interval = 0/0, render = function() return {} end }",
        )
        .unwrap_err();
        assert!(e.contains("interval"), "{e}");

        let (_, rt) = Runtime::load(
            "n",
            r#"return { render = function()
                return { tostring(wsx.exec({ "true" }, { timeout = 0/0 }).code) }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["0"]
        );
    }

    #[test]
    fn read_file_refuses_non_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let (_, rt) = Runtime::load(
            "r",
            r#"return { render = function()
                local v, err = wsx.read_file("sub")
                return { tostring(v), err }
            end }"#,
        )
        .unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["nil", "not a regular file"]
        );
    }

    #[test]
    fn memory_use_is_capped() {
        let (_, rt) = Runtime::load(
            "m",
            r#"return { render = function()
                local t = {}
                for i = 1, 1e9 do t[i] = ("x"):rep(64) .. i end
                return {}
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let e = rt.render(&snap_in(dir.path()), 10).unwrap_err();
        assert!(e.contains("memory") || e.contains("too long"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_returns_when_a_background_child_holds_the_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let out = run_command(
            &["sh".into(), "-c".into(), "sleep 30 & echo hi".into()],
            dir.path(),
            Duration::from_millis(300),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(out.timed_out);
        assert_eq!(out.code, Some(0));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_returns_output_of_a_quick_program() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_command(
            &[
                "sh".into(),
                "-c".into(),
                "echo out; echo err >&2; exit 3".into(),
            ],
            dir.path(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(!out.timed_out);
        assert_eq!(out.code, Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "out\n");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "err\n");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_kills_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let out = run_command(
            &["sh".into(), "-c".into(), "sleep 10 & sleep 10".into()],
            dir.path(),
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.code, None);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn exec_time_does_not_count_against_the_budget() {
        let (_, rt) = Runtime::load(
            "x",
            r#"return { render = function()
                wsx.exec({ "sleep", "2.5" })
                local s = 0
                for i = 1, 1000 do s = s + i end
                return { tostring(s) }
            end }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            texts(&rt.render(&snap_in(dir.path()), 10).unwrap()),
            vec!["500500"]
        );
    }
}
