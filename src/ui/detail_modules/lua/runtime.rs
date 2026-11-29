//! One user module's Lua state: loading the file into a sandboxed VM,
//! the `wsx` API, the time budget, and calling `render`.
//!
//! A [`Runtime`] is not `Send` (it owns a `Lua`); it is created and used
//! on the module's worker thread only.

use super::context::Snapshot;
use super::spans::{Body, parse_body};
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
/// Lua time one `render` may take, not counting `wsx.exec` waits.
pub const RENDER_BUDGET: Duration = Duration::from_secs(2);
/// How often (in VM instructions) the budget is checked.
const HOOK_EVERY: u32 = 10_000;

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const MIN_INTERVAL: Duration = Duration::from_secs(1);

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
}

pub struct Runtime {
    lua: Lua,
    render: Function,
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
        let lua = sandbox(cwd.clone(), deadline.clone()).map_err(|e| describe(&e))?;

        deadline.set(Some(Instant::now() + LOAD_BUDGET));
        let ret = lua
            .load(source)
            .set_name(format!("@{name}.lua"))
            .eval::<Value>();
        deadline.set(None);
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
        let def = ModuleDef {
            title: opt_string(&module, "title")?,
            description: opt_string(&module, "description")?.unwrap_or_default(),
            interval: match module.get::<Value>("interval").map_err(|e| describe(&e))? {
                Value::Nil => DEFAULT_INTERVAL,
                Value::Integer(n) => Duration::from_secs(n.max(0) as u64).max(MIN_INTERVAL),
                Value::Number(n) if n.is_finite() => {
                    Duration::from_secs_f64(n.max(0.0)).max(MIN_INTERVAL)
                }
                other => {
                    return Err(format!(
                        "`interval` must be a number of seconds, got {}",
                        other.type_name()
                    ));
                }
            },
        };
        Ok((
            def,
            Runtime {
                lua,
                render,
                cwd,
                deadline,
            },
        ))
    }

    /// Call `render(ctx, width)` and parse what it returns.
    pub fn render(&self, snap: &Snapshot, width: u16) -> Result<Body, String> {
        let ctx = snap.to_lua(&self.lua).map_err(|e| describe(&e))?;
        *self.cwd.borrow_mut() = Some(snap.worktree.clone());
        self.deadline.set(Some(Instant::now() + RENDER_BUDGET));
        let ret = self.render.call::<Value>((ctx, width));
        self.deadline.set(None);
        *self.cwd.borrow_mut() = None;
        let body = parse_body(ret.map_err(|e| describe(&e))?);
        // Free the snapshot tables now rather than whenever the GC gets
        // to them; renders are seconds apart, so this is cheap.
        let _ = self.lua.gc_collect();
        body
    }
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
) -> mlua::Result<Lua> {
    let libs = StdLib::STRING
        | StdLib::TABLE
        | StdLib::MATH
        | StdLib::UTF8
        | StdLib::COROUTINE
        | StdLib::OS;
    let lua = Lua::new_with(libs, LuaOptions::default())?;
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
                return Err(lua_err("wsx.exec is only available inside render"));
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
                    "wsx.read_file: a relative path needs a workspace (call it inside render)",
                ));
            };
            let read = std::fs::File::open(&path).and_then(|f| {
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

/// Run `argv` (no shell) in `dir`, killing it after `timeout`. On unix
/// the program gets its own process group and the whole group is
/// killed, so a grandchild holding the output pipes can't hang us.
pub fn run_command(argv: &[String], dir: &Path, timeout: Duration) -> std::io::Result<ExecOutput> {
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
    let mut child = cmd.spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = pipe {
                let mut p = p.take(MAX_OUTPUT);
                let _ = p.read_to_end(&mut buf);
                // Keep reading past the cap so the program isn't blocked
                // on a full pipe.
                let _ = std::io::copy(&mut p.into_inner(), &mut std::io::sink());
            }
            buf
        })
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

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            kill(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(ExecOutput {
        code: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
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
        let mut s = Snapshot::from_ctx(&stub_context());
        s.worktree = dir.to_path_buf();
        s
    }

    fn texts(body: &Body) -> Vec<String> {
        body.iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect())
            .collect()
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
    fn the_todos_example_renders_this_repo() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/examples/modules/todos.lua");
        let (_, rt) = Runtime::load("todos", &std::fs::read_to_string(path).unwrap()).unwrap();
        let body = rt
            .render(&snap_in(Path::new(env!("CARGO_MANIFEST_DIR"))), 40)
            .unwrap();
        assert!(!body.is_empty());
        assert!(
            texts(&body).iter().all(|l| l.chars().count() <= 40),
            "{body:?}"
        );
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
