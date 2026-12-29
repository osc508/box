use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub mod debug;
pub mod events;
mod remote;
mod watch;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    pub tabs: Vec<Tab>,
    /// Its tabs couldn't be read this time (e.g. the server didn't answer
    /// in time), so `tabs` is empty rather than accurate.
    pub stale: bool,
    /// Its tabs weren't asked for this time (see `list_sessions_where`),
    /// so `tabs` is empty rather than accurate.
    pub skipped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Tab {
    #[serde(rename = "tab_id")]
    pub id: u64,
    pub position: usize,
    pub name: String,
    pub active: bool,
    #[serde(skip)]
    pub panes: Vec<Pane>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Pane {
    pub id: u64,
    pub tab_id: u64,
    pub title: String,
    pub is_plugin: bool,
    pub is_focused: bool,
    pub is_floating: bool,
    pub is_suppressed: bool,
    /// Whether the pane is zoomed to fill its tab. Zellij keeps reporting
    /// the tab's other panes, with their old geometry, while it's hidden.
    #[serde(default)]
    pub is_fullscreen: bool,
    /// The command zellij reports for the pane's process.
    pub pane_command: Option<String>,
    pub pane_cwd: Option<String>,
    /// The plugin running in a plugin pane, e.g. `compact-bar`.
    #[serde(default)]
    pub plugin_url: Option<String>,
    #[serde(default)]
    pub attention: Attention,
    #[serde(default)]
    pub program_status: Vec<ProgramStatus>,
    /// Set for command panes, e.g. ones from a layout's `command=`.
    #[serde(default)]
    pub terminal_command: Option<String>,
    /// Whether a command pane is waiting for Enter, either because it
    /// started suspended or because its command stopped.
    #[serde(default)]
    pub is_held: bool,
    /// Where the pane sits in the tab, in cells, including its frame.
    #[serde(default)]
    pub pane_x: usize,
    #[serde(default)]
    pub pane_y: usize,
    #[serde(default)]
    pub pane_columns: usize,
    #[serde(default)]
    pub pane_rows: usize,
    /// The pane's content area, inside its frame.
    #[serde(default)]
    pub pane_content_x: usize,
    #[serde(default)]
    pub pane_content_y: usize,
    #[serde(default)]
    pub pane_content_columns: usize,
    #[serde(default)]
    pub pane_content_rows: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Attention {
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ProgramStatus {
    pub state: String,
    #[serde(default)]
    pub kind: Option<String>,
}

fn is_busy_state(state: &str) -> bool {
    matches!(state, "Working" | "Busy")
}

fn is_blocked_state(state: &str) -> bool {
    let state: String = state.chars().filter(|c| *c != '_').collect();
    ["needsyou", "blocked", "failed", "error"].iter().any(|s| state.eq_ignore_ascii_case(s))
}

fn is_failed_state(state: &str) -> bool {
    ["failed", "error"].iter().any(|s| state.eq_ignore_ascii_case(s))
}

/// Why an agent is waiting on the user, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Alert {
    Failed,
    Permission,
    Auth,
    Question,
    Blocked,
}

/// Where an agent tab stands, for the sidebar's activity view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Activity {
    Blocked,
    Working,
    Done,
    /// At rest without having reported `done`. Programs that never report
    /// `done` (e.g. OpenCode) go idle when they finish, so callers decide
    /// whether this counts as done.
    Idle,
}

impl Pane {
    /// Whether a program in this pane, such as an agent, reports its status.
    pub fn is_agent(&self) -> bool {
        !self.is_plugin && !self.program_status.is_empty()
    }

    /// Whether a program in this pane is waiting on the user, e.g. an
    /// agent asking a question or one that failed.
    pub fn is_blocked(&self) -> bool {
        is_blocked_state(&self.attention.status) || self.program_status.iter().any(|p| is_blocked_state(&p.state))
    }

    /// Why this pane is blocked, if it is.
    pub fn alert(&self) -> Option<Alert> {
        if !self.is_blocked() {
            return None;
        }
        if is_failed_state(&self.attention.status) || self.program_status.iter().any(|p| is_failed_state(&p.state)) {
            return Some(Alert::Failed);
        }
        let kind = self.program_status.iter().filter(|p| is_blocked_state(&p.state)).find_map(|p| p.kind.as_deref());
        Some(match kind {
            Some(k) if k.eq_ignore_ascii_case("permission") => Alert::Permission,
            Some(k) if k.eq_ignore_ascii_case("auth") => Alert::Auth,
            Some(k) if k.eq_ignore_ascii_case("question") => Alert::Question,
            _ => Alert::Blocked,
        })
    }

    /// Whether a program in this pane (e.g. an agent) reports that it's working.
    pub fn is_busy(&self) -> bool {
        is_busy_state(&self.attention.status)
            || self.program_status.iter().any(|p| is_busy_state(&p.state))
    }

    /// Whether a program in this pane reports that it finished.
    pub fn is_done(&self) -> bool {
        self.program_status.iter().any(|p| p.state.eq_ignore_ascii_case("done"))
    }

    /// Whether this is a command pane, which zellij can hold (suspend)
    /// and rerun.
    pub fn is_command(&self) -> bool {
        !self.is_plugin && self.terminal_command.is_some()
    }

    /// Whether this command pane is held, waiting for Enter to run.
    pub fn is_suspended(&self) -> bool {
        self.is_command() && self.is_held
    }

    /// Whether zellij draws a frame around the pane. Sessions started
    /// before box turned frames on have none.
    pub fn has_frame(&self) -> bool {
        self.pane_content_y > self.pane_y
    }

    /// The id zellij's `--pane-id` options take.
    pub fn qualified_id(&self) -> String {
        format!("{}_{}", if self.is_plugin { "plugin" } else { "terminal" }, self.id)
    }
}

impl Tab {
    pub fn is_busy(&self) -> bool {
        self.panes.iter().any(|p| !p.is_plugin && p.is_busy())
    }

    /// Whether any pane is a command pane, which makes the tab one that
    /// can be suspended and resumed.
    pub fn is_launcher(&self) -> bool {
        self.panes.iter().any(Pane::is_command)
    }

    /// Whether any command pane is held, waiting for Enter to run.
    pub fn is_suspended(&self) -> bool {
        self.panes.iter().any(Pane::is_suspended)
    }

    /// The actions that start every held command pane.
    pub fn resume_actions(&self) -> Vec<Vec<String>> {
        self.panes
            .iter()
            .filter(|p| p.is_suspended())
            .map(|p| vec!["write".into(), "--pane-id".into(), p.qualified_id(), "13".into()])
            .collect()
    }

    /// The actions that interrupt every running command pane, which zellij
    /// then holds so it can be rerun. Held panes are skipped: Ctrl-C there
    /// would close them.
    pub fn suspend_actions(&self) -> Vec<Vec<String>> {
        self.panes
            .iter()
            .filter(|p| p.is_command() && !p.is_held)
            .map(|p| vec!["write".into(), "--pane-id".into(), p.qualified_id(), "3".into()])
            .collect()
    }

    /// The most urgent state of the tab's agent panes, or `None` when no
    /// pane runs a program that reports its status.
    pub fn activity(&self) -> Option<Activity> {
        self.panes
            .iter()
            .filter(|p| p.is_agent())
            .map(|p| {
                if p.is_blocked() {
                    Activity::Blocked
                } else if p.is_busy() {
                    Activity::Working
                } else if p.is_done() {
                    Activity::Done
                } else {
                    Activity::Idle
                }
            })
            .min()
    }

    /// The titles of the tab's agent panes, which agents change when they
    /// start a new thread.
    pub fn agent_titles(&self) -> Vec<&str> {
        self.panes.iter().filter(|p| p.is_agent()).map(|p| p.title.as_str()).collect()
    }

    /// The most urgent reason one of the tab's agents is waiting on the user.
    pub fn alert(&self) -> Option<Alert> {
        self.panes.iter().filter(|p| p.is_agent()).filter_map(Pane::alert).min()
    }

    /// The compact bar along the bottom of the tab, from box's layout.
    /// box keeps it out of sight so the bar only shows in other clients,
    /// such as the web client or a plain `zellij attach`.
    pub fn bottom_bar(&self) -> Option<&Pane> {
        let tiled = || self.panes.iter().filter(|p| !p.is_floating && !p.is_suppressed && p.pane_rows > 0);
        let bottom = tiled().map(|p| p.pane_y + p.pane_rows).max()?;
        tiled().find(|p| {
            p.is_plugin
                && p.plugin_url.as_deref().is_some_and(|u| u.ends_with("compact-bar"))
                && p.pane_y + p.pane_rows == bottom
        })
    }

    /// The pane the user is looking at in this tab.
    pub fn focused_pane(&self) -> Option<&Pane> {
        let visible = || self.panes.iter().filter(|p| !p.is_plugin && !p.is_suppressed);
        visible().find(|p| p.is_focused && !p.is_floating).or_else(|| visible().next())
    }
}

/// Where zellij is, as last found by `locate`.
static BINARY: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// Overrides where zellij is looked for, e.g. `BOX_ZELLIJ_PATH=/nonexistent`
/// to see what Box does without it.
pub const BINARY_ENV: &str = "BOX_ZELLIJ_PATH";

/// The OSC 508 zellij, relative to HOME. Programs in panes only reach Box's
/// accessibility tree through a zellij that passes OSC 508 on, so it's
/// preferred to any on PATH.
const OSC508_ZELLIJ: &str = "osc508/zellij-osc508/target/release/zellij";

/// Look for zellij again: `$BOX_ZELLIJ_PATH` if set, otherwise the OSC 508
/// zellij if it's built, otherwise on PATH. The result is what every
/// zellij command run from then on uses.
pub fn locate() -> Option<PathBuf> {
    let found = match std::env::var_os(BINARY_ENV).filter(|v| !v.is_empty()) {
        Some(path) => Some(PathBuf::from(path)).filter(|p| p.is_file()),
        None => std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(OSC508_ZELLIJ))
            .filter(|p| p.is_file())
            .or_else(|| {
                std::env::var_os("PATH")
                    .and_then(|p| std::env::split_paths(&p).map(|d| d.join("zellij")).find(|f| f.is_file()))
            }),
    };
    *BINARY.write().unwrap_or_else(|e| e.into_inner()) = found.clone();
    found
}

/// The zellij to run: the one `locate` found, or `zellij` from PATH.
pub fn binary() -> PathBuf {
    BINARY.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| "zellij".into())
}

fn zellij() -> Command {
    let mut cmd = Command::new(binary());
    // Allow driving zellij from inside a zellij pane.
    cmd.env_remove("ZELLIJ").env_remove("ZELLIJ_SESSION_NAME");
    cmd
}

/// Hosts Box has started sessions on, as given to ssh (e.g.
/// `user@example.com`). Their sessions go by `host:name`. Remembered
/// across restarts with the sessions, in `remote_sessions_path`.
static HOSTS: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

/// The `host:name` keys of the remote sessions Box started. Only these
/// are shown, not every session running on their hosts.
static REMOTE_SESSIONS: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

/// Marks a `zellij()` command as one to run on a remote host. `resolve`
/// turns it into an ssh command just before it runs.
const HOST_ENV: &str = "BOX_SSH_HOST";

/// Remote queries go through ssh, whose first connection to a host can
/// take a while, so they get at least this long.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(10);

/// Show the session `name` on `host` from now on, returning its key.
pub fn add_remote_session(host: &str, name: &str) -> String {
    let key = remember_remote_session(host, name);
    save_remote_sessions();
    key
}

fn remember_remote_session(host: &str, name: &str) -> String {
    let mut hosts = HOSTS.write().unwrap_or_else(|e| e.into_inner());
    if !hosts.iter().any(|h| h == host) {
        hosts.push(host.to_string());
    }
    let key = remote_key(host, name);
    let mut sessions = REMOTE_SESSIONS.write().unwrap_or_else(|e| e.into_inner());
    if !sessions.contains(&key) {
        sessions.push(key.clone());
    }
    key
}

/// Stop showing a remote session, e.g. one that couldn't be started or
/// was closed.
pub fn forget_remote_session(key: &str) {
    REMOTE_SESSIONS.write().unwrap_or_else(|e| e.into_inner()).retain(|k| k != key);
    RESTORED.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| k != key);
    save_remote_sessions();
}

/// Remote sessions shown when Box last quit, which are shown again once
/// their host lists them, and forgotten if it answers without them.
static RESTORED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Where the remote sessions Box shows are remembered across restarts.
///
/// ```kdl
/// session "user@example.com" "amber-river"
/// ```
fn remote_sessions_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join("Library/Application Support/Box/remote-sessions.kdl"))
}

/// Show the remote sessions Box was showing when it last quit, once their
/// hosts list them. Call once at startup.
pub fn restore_remote_sessions() {
    let Some(text) = remote_sessions_path().and_then(|p| std::fs::read_to_string(p).ok()) else { return };
    let mut restored = RESTORED.lock().unwrap_or_else(|e| e.into_inner());
    for (host, name) in parse_remote_sessions(&text) {
        restored.push(remember_remote_session(&host, &name));
    }
}

fn parse_remote_sessions(text: &str) -> Vec<(String, String)> {
    let Ok(doc) = text.parse::<kdl::KdlDocument>() else { return vec![] };
    doc.nodes()
        .iter()
        .filter(|n| n.name().value() == "session")
        .filter_map(|n| {
            let host = n.get(0)?.value().as_string()?;
            let name = n.get(1)?.value().as_string()?;
            Some((host.to_string(), name.to_string()))
        })
        .collect()
}

fn serialize_remote_sessions(sessions: &[(String, String)]) -> String {
    let mut doc = kdl::KdlDocument::new();
    for (host, name) in sessions {
        let mut node = kdl::KdlNode::new("session");
        node.push(kdl::KdlEntry::new(host.clone()));
        node.push(kdl::KdlEntry::new(name.clone()));
        doc.nodes_mut().push(node);
    }
    doc.to_string()
}

fn save_remote_sessions() {
    let Some(path) = remote_sessions_path() else { return };
    let keys = REMOTE_SESSIONS.read().unwrap_or_else(|e| e.into_inner()).clone();
    let sessions: Vec<_> = keys
        .iter()
        .filter_map(|k| match split_key(k) {
            (Some(host), name) => Some((host, name.to_string())),
            (None, _) => None,
        })
        .collect();
    let result = (|| {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("kdl.tmp");
        std::fs::write(&tmp, serialize_remote_sessions(&sessions))?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = result {
        eprintln!("box: couldn't save remote sessions: {e}");
    }
}

/// Forget the restored sessions on `host` that it no longer has.
fn prune_restored(host: &str, running: &[String]) {
    let gone: Vec<String> = {
        let mut restored = RESTORED.lock().unwrap_or_else(|e| e.into_inner());
        let (mine, others): (Vec<_>, Vec<_>) =
            restored.drain(..).partition(|k| split_key(k).0.as_deref() == Some(host));
        *restored = others;
        mine.into_iter().filter(|k| !running.iter().any(|n| remote_key(host, n) == *k)).collect()
    };
    for key in gone {
        forget_remote_session(&key);
    }
}

fn is_started_remote_session(key: &str) -> bool {
    REMOTE_SESSIONS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|k| k == key)
}

#[cfg(test)]
fn set_hosts(hosts: Vec<String>) {
    *HOSTS.write().unwrap_or_else(|e| e.into_inner()) = hosts;
}

fn hosts() -> Vec<String> {
    HOSTS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The host a session key belongs to, and the name zellij knows the
/// session by there. Local sessions have no host.
pub fn split_key(key: &str) -> (Option<String>, &str) {
    for host in hosts() {
        if let Some(name) = key.strip_prefix(&host).and_then(|r| r.strip_prefix(':')) {
            return (Some(host), name);
        }
    }
    (None, key)
}

pub fn is_remote(key: &str) -> bool {
    split_key(key).0.is_some()
}

fn remote_key(host: &str, name: &str) -> String {
    format!("{host}:{name}")
}

/// `zellij()` for the session `key`'s host, and the name to pass it.
fn zellij_for(key: &str) -> (Command, &str) {
    let (host, name) = split_key(key);
    (zellij_on(host.as_deref()), name)
}

fn zellij_on(host: Option<&str>) -> Command {
    let mut cmd = zellij();
    if let Some(host) = host {
        cmd.env(HOST_ENV, host);
    }
    cmd
}

/// ssh options sharing one connection per host between Box's many short
/// zellij commands, and never prompting, since nothing could answer.
fn ssh_options() -> Vec<String> {
    [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "ControlMaster=auto",
        "-o",
        "ControlPath=/tmp/box-ssh-%C",
        "-o",
        "ControlPersist=120",
        "-o",
        "ServerAliveInterval=10",
    ]
    .map(String::from)
    .to_vec()
}

/// An ssh command running the shell command `line` on `host`.
fn ssh(host: &str, line: &str) -> Command {
    let mut ssh = Command::new("ssh");
    ssh.args(ssh_target(host)).arg("--").arg(line);
    ssh
}

/// The ssh options and destination that reach `host`, which may end
/// with `:port`.
fn ssh_target(host: &str) -> Vec<String> {
    let mut args = ssh_options();
    match host.rsplit_once(':') {
        Some((dest, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            args.extend(["-p".into(), port.into(), dest.into()]);
        }
        _ => args.push(host.into()),
    }
    args
}

/// The host in an address like `ssh://user@example.com:2222`, as
/// `user@example.com:2222`. The `ssh://` is optional.
pub fn parse_host(address: &str) -> Result<String> {
    let host = address.trim();
    let host = host.strip_prefix("ssh://").unwrap_or(host).trim_end_matches('/');
    let (dest, port) = match host.rsplit_once(':') {
        Some((dest, port)) => (dest, Some(port)),
        None => (host, None),
    };
    let name = dest.rsplit_once('@').map_or(dest, |(_, h)| h);
    if name.is_empty() || dest.starts_with('-') || dest.starts_with('@') {
        bail!("{address:?} isn't a host, e.g. ssh://user@example.com");
    }
    if dest.chars().any(|c| c.is_whitespace() || "/:'\"\\`$;&|<>()".contains(c)) {
        bail!("{address:?} isn't a valid ssh address");
    }
    if let Some(port) = port
        && !port.parse::<u16>().is_ok_and(|p| p > 0)
    {
        bail!("{port:?} isn't a valid port");
    }
    Ok(host.to_string())
}

/// Start a session in the background on the remote host in `key`, with
/// box's config, so attaching to it lands in a session that's ready.
/// Closes zellij's welcome popup, which zellij on Linux shows in every
/// new session until it's told never to.
pub fn create_remote_session(key: &str) -> Result<()> {
    let (Some(host), name) = split_key(key) else { bail!("{key} isn't on a remote host") };
    remote::sync(&host)?;
    let config = remote::config_path(&host).context("box's config isn't on the host")?;
    // Over ssh without a terminal, the server would get no TERM, and the
    // shells in its panes would draw for a dumb terminal.
    run_with_timeout(
        zellij_on(Some(&host))
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .args(["--config", &config, "attach", "--create-background", name]),
        DELETE_TIMEOUT,
    )?;
    // Bounded by time rather than tries: each check is a round trip to the
    // host, which can take half a second, and not every host shows it.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let panes = list_panes(key).unwrap_or_default();
        if let Some(welcome) = panes.iter().find(|p| p.is_plugin && p.plugin_url.as_deref() == Some("configuration")) {
            let _ = action(key, &["close-pane", "--pane-id", &welcome.qualified_id()]);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_=/.,:@%+".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The command to actually run for `cmd`: itself, or for a remote one, an
/// ssh command running it on the host with the same arguments and env.
fn resolve(cmd: &Command) -> (Command, bool) {
    let host = cmd
        .get_envs()
        .find(|(k, _)| *k == HOST_ENV)
        .and_then(|(_, v)| v)
        .map(|v| v.to_string_lossy().into_owned());
    let Some(host) = host else {
        let mut copy = Command::new(cmd.get_program());
        copy.args(cmd.get_args());
        for (k, v) in cmd.get_envs() {
            match v {
                Some(v) => copy.env(k, v),
                None => copy.env_remove(k),
            };
        }
        return (copy, false);
    };
    let mut line = vec!["env".to_string()];
    for (k, v) in cmd.get_envs() {
        if let Some(v) = v
            && k != HOST_ENV
        {
            line.push(shell_quote(&format!("{}={}", k.to_string_lossy(), v.to_string_lossy())));
        }
    }
    line.push("zellij".into());
    line.extend(cmd.get_args().map(|a| shell_quote(&a.to_string_lossy())));
    (ssh(&host, &line.join(" ")), true)
}

/// How long a query run on every poll may take. A session whose server
/// stops responding would otherwise hold up the poll for every session.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// How long an action the user asked for (switching tabs, renaming) may
/// take before it's given up on.
const ACTION_TIMEOUT: Duration = Duration::from_secs(5);

/// Killing a session can take a while.
const DELETE_TIMEOUT: Duration = Duration::from_secs(10);

/// `--session=<name>`, in one argument so a name starting with `-` isn't
/// read as an option.
fn session_flag(session: &str) -> String {
    format!("--session={session}")
}

/// Like `output`, but fails unless zellij exits successfully.
fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<String> {
    let out = output(cmd, timeout)?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Run zellij, killing it if it hasn't finished within `timeout`. Every
/// call is recorded by `debug`.
fn output(cmd: &mut Command, timeout: Duration) -> Result<std::process::Output> {
    let call = debug::begin(cmd);
    let fault = debug::fault(&call);
    let fault_note = fault.map(|f| f.map_or("hang".to_string(), |d| format!("delayed {}ms", d.as_millis())));
    let result = output_inner(cmd, timeout, fault);
    let (outcome, detail) = match &result {
        Ok(out) if out.status.success() => (debug::Outcome::Ok, None),
        Ok(out) => (debug::Outcome::Failed, Some(String::from_utf8_lossy(&out.stderr).trim().to_string())),
        Err(e) if e.to_string().contains("didn't respond within") => (debug::Outcome::TimedOut, Some(format!("{e:#}"))),
        Err(e) => (debug::Outcome::SpawnFailed, Some(format!("{e:#}"))),
    };
    debug::finish(call, outcome, detail, fault_note);
    result
}

fn output_inner(cmd: &mut Command, timeout: Duration, fault: Option<Option<Duration>>) -> Result<std::process::Output> {
    use std::os::unix::process::CommandExt;
    let (mut cmd, remote) = resolve(cmd);
    let timeout = if remote { timeout.max(REMOTE_TIMEOUT) } else { timeout };
    match fault {
        Some(Some(delay)) if delay < timeout => std::thread::sleep(delay),
        Some(_) => {
            std::thread::sleep(timeout);
            bail!("zellij didn't respond within {}s", timeout.as_secs());
        }
        None => {}
    }
    // `resolve` doesn't carry stdio over, and nothing run here reads
    // stdin; ssh would otherwise hold on to Box's.
    cmd.stdin(Stdio::null());
    // In its own process group, so anything it starts is killed with it
    // and can't keep the pipes (and the threads reading them) open.
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("zellij isn't installed, or isn't on PATH")
        }
        Err(e) => return Err(e).context("failed to run zellij"),
    };
    // Read the pipes as zellij writes, so a large reply can't fill them
    // and block it.
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + timeout;
    let status = loop {
        let waited = child.try_wait();
        if let Ok(Some(status)) = waited {
            break status;
        }
        if waited.is_err() || Instant::now() >= deadline {
            // SAFETY: kill(2) with the child's process group id.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            waited.context("failed to wait for zellij")?;
            bail!("zellij didn't respond within {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// `zellij list-sessions` output, one session per line. zellij exits with
/// an error when there are no sessions, so a failure that prints nothing
/// to stdout means none.
fn session_lines(timeout: Duration) -> Result<String> {
    session_lines_on(None, timeout)
}

fn session_lines_on(host: Option<&str>, timeout: Duration) -> Result<String> {
    let start = Instant::now();
    let out = output(zellij_on(host).args(["list-sessions", "--no-formatting"]), timeout)?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && !stdout.trim().is_empty() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if host.is_none() {
        debug::note_listing(&stdout, start.elapsed());
    }
    Ok(stdout)
}

pub fn list_sessions() -> Result<Vec<Session>> {
    list_sessions_where(|_| true).map(|l| l.sessions)
}

/// Like `list_sessions`, but reuses the last listing's names when no
/// session has started, stopped or been renamed since (see
/// `poll_sessions_where`). For refreshing after something that can't.
pub fn refresh_sessions() -> Result<Vec<Session>> {
    poll_sessions_where(|_| true).map(|l| l.sessions)
}

/// A session list and how long zellij took to list the sessions,
/// without reading their tabs. `took` is None when the names were
/// already known (see `poll_sessions_where`).
pub struct Listing {
    pub sessions: Vec<Session>,
    pub took: Option<Duration>,
}

/// Like `list_sessions`, but only reads the tabs of sessions `read`
/// accepts. The others come back with `skipped` set and no tabs. Every
/// session is a separate zellij server, and each read is three zellij
/// processes talking to it, so this keeps a poll's cost down when there
/// are many sessions.
pub fn list_sessions_where(read: impl Fn(&str) -> bool + Sync) -> Result<Listing> {
    debug::count("listing.requested");
    list_fresh(read)
}

fn list_fresh(read: impl Fn(&str) -> bool + Sync) -> Result<Listing> {
    let (names, took) = list_names()?;
    Ok(read_sessions(names, Some(took), read))
}

/// Like `list_sessions_where`, but for polling: reuses the last listing's
/// names while no session seems to have started, stopped or been
/// renamed since, instead of running `zellij list-sessions` again.
pub fn poll_sessions_where(read: impl Fn(&str) -> bool + Sync) -> Result<Listing> {
    match watch::cached_names() {
        Ok(mut names) => {
            debug::count("listing.cached");
            names.extend(remote_names(false));
            Ok(read_sessions(names, None, read))
        }
        Err(why) => {
            debug::count(&format!("listing.{why}"));
            list_fresh(read)
        }
    }
}

/// The running sessions' names, and how long listing them took.
fn list_names() -> Result<(Vec<String>, Duration)> {
    watch::listing();
    let start = Instant::now();
    let out = session_lines(QUERY_TIMEOUT)?;
    let took = start.elapsed();
    // Exited sessions are resurrectable but not running; skip them.
    let mut names = running_sessions(&out);
    watch::listed(&names);
    names.extend(remote_names(true));
    Ok((names, took))
}

/// How often remote hosts' sessions are listed while polling. Nothing
/// says when they change, as the socket watch does for local ones.
const REMOTE_LIST_EVERY: Duration = Duration::from_secs(5);

/// Each host's running sessions from when they were last listed.
static REMOTE_NAMES: std::sync::Mutex<Vec<(String, Vec<String>, Instant)>> = std::sync::Mutex::new(Vec::new());

/// The running sessions Box started on remote hosts, as `host:name` keys.
/// Hosts listed within `REMOTE_LIST_EVERY` aren't asked again unless
/// `fresh`.
/// A host that can't be reached keeps the sessions it last had, so a
/// dropped connection doesn't make them vanish from the sidebar. Hosts
/// that answer get box's config and plugin brought up to date.
fn remote_names(fresh: bool) -> Vec<String> {
    let hosts = hosts();
    let cached = REMOTE_NAMES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let previous = |host: &str| cached.iter().find(|(h, ..)| h == host);
    let listed: Vec<(String, Vec<String>, Instant)> = std::thread::scope(|scope| {
        let handles: Vec<_> = hosts
            .iter()
            .map(|host| {
                let due = fresh || previous(host).is_none_or(|(_, _, at)| at.elapsed() >= REMOTE_LIST_EVERY);
                due.then(|| {
                    scope.spawn(move || {
                        let names = session_lines_on(Some(host), QUERY_TIMEOUT).map(|o| running_sessions(&o))?;
                        if let Err(e) = remote::sync(host) {
                            eprintln!("box: setting up {host}: {e:#}");
                        }
                        anyhow::Ok(names)
                    })
                })
            })
            .collect();
        hosts
            .iter()
            .zip(handles)
            .map(|(host, handle)| {
                let listed = handle
                    .and_then(|h| h.join().ok())
                    .and_then(|r| r.inspect_err(|e| eprintln!("box: listing sessions on {host}: {e:#}")).ok());
                match (listed, previous(host)) {
                    (Some(names), _) => {
                        prune_restored(host, &names);
                        (host.clone(), names, Instant::now())
                    }
                    (None, Some((_, old, _))) => (host.clone(), old.clone(), Instant::now()),
                    (None, None) => (host.clone(), vec![], Instant::now()),
                }
            })
            .collect()
    });
    let names = listed
        .iter()
        .flat_map(|(host, names, _)| names.iter().map(|n| remote_key(host, n)))
        .filter(|key| is_started_remote_session(key))
        .collect();
    *REMOTE_NAMES.lock().unwrap_or_else(|e| e.into_inner()) = listed;
    names
}

fn read_sessions(names: Vec<String>, took: Option<Duration>, read: impl Fn(&str) -> bool + Sync) -> Listing {
    events::retain(&names);
    // Each query is a separate zellij process talking to the server, so
    // query every session at once rather than one after another.
    let read = &read;
    let sessions = std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .iter()
            .map(|name| match events::tabs(name) {
                Some(tabs) => Some(Ok(tabs)),
                None => read(name).then(|| Err(scope.spawn(move || list_tabs_and_clients(name)))),
            })
            .collect();
        names
            .iter()
            .zip(handles)
            .map(|(name, handle)| match handle {
                Some(Ok(tabs)) => Session { name: name.clone(), stale: false, skipped: false, tabs },
                Some(Err(handle)) => {
                    let polled = handle.join().ok().and_then(Result::ok);
                    if let Some((tabs, attached)) = &polled {
                        events::note_polled(name, tabs, *attached);
                    }
                    let tabs = polled.map(|(tabs, _)| tabs);
                    Session { name: name.clone(), stale: tabs.is_none(), skipped: false, tabs: tabs.unwrap_or_default() }
                }
                None => Session { name: name.clone(), tabs: vec![], stale: false, skipped: true },
            })
            .collect()
    });
    Listing { sessions, took }
}

/// The sessions named, with the tabs their plugins last pushed. Sessions
/// without push updates come back `skipped`. Starts no zellij processes.
pub fn pushed_sessions(names: &[String]) -> Vec<Session> {
    names
        .iter()
        .map(|name| match events::tabs(name) {
            Some(tabs) => Session { name: name.clone(), tabs, stale: false, skipped: false },
            None => Session { name: name.clone(), tabs: vec![], stale: false, skipped: true },
        })
        .collect()
}

/// Names of the running sessions in `list-sessions` output. Exited
/// sessions are listed with "(EXITED - attach to resurrect)" after the
/// name; only look for that there, not in the name itself.
fn running_sessions(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            (!words.any(|w| w.starts_with("(EXITED"))).then(|| name.to_string())
        })
        .collect()
}

/// The running sessions on `host`, for offering to attach to, with box's
/// config and plugin brought up to date there so attaching can use them.
pub fn list_remote_sessions(host: &str) -> Result<Vec<String>> {
    let names = running_sessions(&session_lines_on(Some(host), REMOTE_TIMEOUT)?);
    remote::sync(host)?;
    Ok(names)
}

/// Bring box's config and plugin on `host` up to date.
pub fn sync_remote_host(host: &str) -> Result<()> {
    remote::sync(host)
}

/// Names of every session, including exited ones that can be resurrected.
pub fn session_names() -> Result<Vec<String>> {
    let out = session_lines(ACTION_TIMEOUT)?;
    Ok(out.lines().filter_map(|line| line.split_whitespace().next().map(str::to_string)).collect())
}

/// Rename a session. zellij only logs a failed rename, so check that the
/// new name took effect.
pub fn rename_session(session: &str, name: &str) -> Result<()> {
    if is_remote(session) {
        bail!("sessions on other machines can't be renamed from Box yet");
    }
    if name.starts_with('-') {
        bail!("session names can't start with -");
    }
    if let Some(line) = session_lines(ACTION_TIMEOUT)?.lines().find(|l| l.split_whitespace().next() == Some(name)) {
        if line.contains("(EXITED") {
            bail!("an exited session named {name} still exists; delete it to reuse the name");
        }
        bail!("a session named {name} already exists");
    }
    action(session, &["rename-session", "--", name])?;
    if !session_names()?.iter().any(|n| n == name) {
        bail!("zellij couldn't rename {session} to {name}");
    }
    Ok(())
}

pub fn list_tabs(session: &str) -> Result<Vec<Tab>> {
    list_tabs_and_clients(session).map(|(tabs, _)| tabs)
}

/// The session's tabs, and whether any client is attached to it.
fn list_tabs_and_clients(session: &str) -> Result<(Vec<Tab>, bool)> {
    let (tabs, panes, focused) = std::thread::scope(|scope| {
        let panes = scope.spawn(|| list_panes(session));
        let focused = scope.spawn(|| client_panes(session));
        let (mut cmd, name) = zellij_for(session);
        let tabs = run_with_timeout(
            cmd.arg(session_flag(name)).args(["action", "list-tabs", "--json", "--state"]),
            QUERY_TIMEOUT,
        );
        let panes = panes.join().unwrap_or_else(|_| bail!("listing panes panicked"));
        let focused = focused.join().unwrap_or_else(|_| bail!("listing clients panicked"));
        (tabs, panes, focused)
    });
    let focused = focused?;
    let attached = !focused.is_empty();
    Ok((assemble(serde_json::from_str(&tabs?)?, panes?, &focused), attached))
}

/// Put each pane in its tab, with focus taken from the panes the
/// session's clients are on.
fn assemble(mut tabs: Vec<Tab>, mut panes: Vec<Pane>, focused: &[(bool, u64)]) -> Vec<Tab> {
    // Zellij can leave `is_focused` set on a pane after focus moves away
    // from it, so trust the panes its clients are on in their tabs.
    for (is_plugin, id) in focused {
        let Some(tab_id) = panes.iter().find(|p| p.id == *id && p.is_plugin == *is_plugin).map(|p| p.tab_id) else {
            continue;
        };
        for p in panes.iter_mut().filter(|p| p.tab_id == tab_id && !p.is_floating) {
            p.is_focused = focused.contains(&(p.is_plugin, p.id));
        }
    }
    tabs.sort_by_key(|t| t.position);
    for tab in &mut tabs {
        tab.panes = panes.iter().filter(|p| p.tab_id == tab.id).cloned().collect();
    }
    tabs
}

pub fn list_panes(session: &str) -> Result<Vec<Pane>> {
    let (mut cmd, name) = zellij_for(session);
    let out =
        run_with_timeout(cmd.arg(session_flag(name)).args(["action", "list-panes", "--json", "--all"]), QUERY_TIMEOUT)?;
    Ok(serde_json::from_str(&out)?)
}

/// The pane each attached client is on, as `(is_plugin, id)`.
fn client_panes(session: &str) -> Result<Vec<(bool, u64)>> {
    let (mut cmd, name) = zellij_for(session);
    let out = run_with_timeout(cmd.arg(session_flag(name)).args(["action", "list-clients"]), QUERY_TIMEOUT)?;
    Ok(out
        .lines()
        .skip(1)
        .filter_map(|line| {
            let pane = line.split_whitespace().nth(1)?;
            let (kind, id) = pane.rsplit_once('_')?;
            Some((kind == "plugin", id.parse().ok()?))
        })
        .collect())
}

pub fn action(session: &str, args: &[&str]) -> Result<()> {
    let (mut cmd, name) = zellij_for(session);
    run_with_timeout(cmd.arg(session_flag(name)).arg("action").args(args), ACTION_TIMEOUT).map(|_| ())
}

/// Focus a pane that was just created. Zellij reports a new pane's id
/// before it has added the pane to the tab, so focusing it straight away
/// can silently do nothing; retry until a client is on it.
pub fn focus_new_pane(session: &str, qualified_id: &str) -> Result<()> {
    let Some((kind, id)) = qualified_id.rsplit_once('_') else { return Ok(()) };
    let target = (kind == "plugin", id.parse::<u64>()?);
    for _ in 0..20 {
        action(session, &["focus-pane-id", qualified_id])?;
        if client_panes(session)?.contains(&target) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Run an action as if issued from inside a terminal pane, so actions like
/// `new-pane --near-current-pane` target that pane rather than the focused
/// one. Returns the action's output.
pub fn action_from_pane(session: &str, pane_id: u64, args: &[&str]) -> Result<String> {
    let (mut cmd, name) = zellij_for(session);
    run_with_timeout(
        cmd.env("ZELLIJ_PANE_ID", pane_id.to_string()).arg(session_flag(name)).arg("action").args(args),
        ACTION_TIMEOUT,
    )
}

pub fn go_to_tab(session: &str, tab_id: u64) -> Result<()> {
    action(session, &["go-to-tab-by-id", &tab_id.to_string()])
}

/// The `move-tab` actions that shift a tab `from` one index `to` another.
pub fn move_tab_actions(tab_id: u64, from: usize, to: usize) -> Vec<Vec<String>> {
    let direction = if to > from { "right" } else { "left" };
    let step = vec!["move-tab".to_string(), "--tab-id".to_string(), tab_id.to_string(), direction.to_string()];
    vec![step; from.abs_diff(to)]
}

/// Delete a session if it has exited, so a session that ended on its own
/// (e.g. its last tab was closed) doesn't linger as resurrectable. The
/// client can exit before the server has finished shutting down, so give
/// a running session a moment to exit; one that stays up is left alone.
pub fn delete_if_exited(key: &str) -> Result<()> {
    let (host, session) = split_key(key);
    for _ in 0..20 {
        let out = session_lines_on(host.as_deref(), ACTION_TIMEOUT)?;
        if !running_sessions(&out).iter().any(|n| n == session) {
            if out.lines().any(|l| l.split_whitespace().next() == Some(session)) {
                delete_session(key)?;
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Kill a session if it's running and delete it so it can't be resurrected.
pub fn delete_session(session: &str) -> Result<()> {
    let (mut cmd, name) = zellij_for(session);
    run_with_timeout(cmd.args(["delete-session", "--force", "--", name]), DELETE_TIMEOUT).map(|_| ())
}

/// Every tab gets a one-row compact bar along the bottom. box hides it
/// (see `Tab::bottom_bar`), but other clients, like the web client, need
/// it to see and switch tabs.
const LAYOUT: &str = "layout {
    default_tab_template {
        children
        pane size=1 borderless=true {
            plugin location=\"compact-bar\"
        }
    }
}
";

/// box's themes, with pane frames drawn in the pane background colour, so
/// frame cells painted before box's pane positions catch up don't show.
const THEMES: &[(&str, &str)] = &[
    ("black", include_str!("../assets/black.kdl")),
    ("darkstar", include_str!("../assets/darkstar.kdl")),
    ("lightstar", include_str!("../assets/lightstar.kdl")),
    ("catppuccin-mocha", include_str!("../assets/catppuccin-mocha.kdl")),
    ("catppuccin-latte", include_str!("../assets/catppuccin-latte.kdl")),
    ("dracula", include_str!("../assets/dracula.kdl")),
    ("nord", include_str!("../assets/nord.kdl")),
    ("gruvbox-dark", include_str!("../assets/gruvbox-dark.kdl")),
    ("tokyo-night", include_str!("../assets/tokyo-night.kdl")),
    ("solarized-dark", include_str!("../assets/solarized-dark.kdl")),
    ("solarized-light", include_str!("../assets/solarized-light.kdl")),
];

static THEME: std::sync::Mutex<&str> = std::sync::Mutex::new("darkstar");

/// Switch to one of box's themes. Running sessions pick it up when zellij
/// notices its config file changed.
pub fn set_theme(name: &str) -> Result<()> {
    let (name, _) = THEMES.iter().find(|(n, _)| *n == name).context("unknown theme")?;
    *THEME.lock().unwrap_or_else(|e| e.into_inner()) = name;
    write_config().map(|_| ())
}

/// Where box's own zellij config lives.
fn config_path() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").context("HOME isn't set")?;
    Ok(std::path::Path::new(&home).join("Library/Application Support/box/zellij/config.kdl"))
}

/// Write box's own zellij config, which starts locked so the native UI owns
/// all the chrome and keys. Pane frames stay on: box hides them and draws
/// its own chrome in the space they take. Sessions are shared with the web
/// client, which shows the compact bar box hides.
/// It replaces the user's zellij config rather than merging with it.
fn write_config() -> Result<std::path::PathBuf> {
    let config = config_path()?;
    let dir = config.parent().context("config has no parent")?.to_path_buf();
    std::fs::create_dir_all(&dir)?;
    let layout = dir.join("layout.kdl");
    write_if_changed(&layout, LAYOUT)?;
    // Box's plugin, which pushes each session's changes to Box (see
    // `events`), runs in the background of every session.
    let plugin = dir.join("plugins/box-events.wasm");
    let plugin = plugin.exists().then(|| plugin.to_string_lossy().into_owned());
    write_if_changed(&config, &config_text(&layout.to_string_lossy(), plugin.as_deref()))?;
    Ok(config)
}

/// The contents of box's zellij config, for a layout and plugin kept at
/// the paths given.
fn config_text(layout: &str, plugin: Option<&str>) -> String {
    let theme = *THEME.lock().unwrap_or_else(|e| e.into_inner());
    let kdl = THEMES.iter().find(|(n, _)| *n == theme).map_or("", |(_, kdl)| kdl);
    let load_plugins = match plugin {
        Some(plugin) => format!("load_plugins {{\n    {:?}\n}}\n", format!("file:{plugin}")),
        None => String::new(),
    };
    format!(
        "default_layout {layout:?}\n\
         default_mode \"locked\"\n\
         pane_frames true\n\
         simplified_ui true\n\
         show_startup_tips false\n\
         show_release_notes false\n\
         web_sharing \"on\"\n\
         theme {theme:?}\n\
         {load_plugins}\
         {SEARCH_KEYBINDS}\
         {kdl}"
    )
}

/// Keys the app's find bar (see app/src/find.rs) sends to drive zellij's
/// scrollback search. The app only sends them while the bar is open, when
/// none of the user's typing reaches zellij.
const SEARCH_KEYBINDS: &str = "keybinds {
    entersearch {
        bind \"Ctrl c\" { ScrollToBottom; SwitchToMode \"Locked\"; }
        bind \"Enter\" { SwitchToMode \"Search\"; }
    }
    search {
        bind \"Ctrl c\" { ScrollToBottom; SwitchToMode \"Locked\"; }
        bind \"Ctrl e\" { SwitchToMode \"EnterSearch\"; }
    }
}
";

/// Running sessions reload their config when it changes, so leave the file
/// alone when it's already right, and otherwise replace it in one step so
/// it's never read half-written.
fn write_if_changed(path: &std::path::Path, contents: &str) -> Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == contents.as_bytes()) {
        return Ok(());
    }
    let tmp = path.with_extension("kdl.tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// A project the user keeps in ~/.config/box/projects: a zellij layout
/// file that new sessions can be started from.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The file name without `.kdl`.
    pub name: String,
    pub path: std::path::PathBuf,
}

/// The projects in ~/.config/box/projects, sorted by name. Files
/// that don't parse as KDL or have no top-level `layout` node are skipped.
pub fn projects() -> Vec<Project> {
    let Some(home) = std::env::var_os("HOME") else { return vec![] };
    projects_in(&std::path::Path::new(&home).join(".config/box/projects"))
}

fn projects_in(dir: &std::path::Path) -> Vec<Project> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut projects: Vec<_> = entries
        .filter_map(|e| {
            let path = e.ok()?.path();
            if path.extension()? != "kdl" {
                return None;
            }
            with_tab_bar(&std::fs::read_to_string(&path).ok()?)?;
            Some(Project { name: path.file_stem()?.to_string_lossy().into_owned(), path })
        })
        .collect();
    projects.sort_by(|a, b| a.name.cmp(&b.name));
    projects
}

/// A host the user keeps in ~/.config/box/hosts, to start remote sessions
/// on without typing its address.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedHost {
    /// The file name without `.kdl`.
    pub name: String,
    pub address: String,
}

fn hosts_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join(".config/box/hosts"))
}

/// The hosts in ~/.config/box/hosts, sorted by name. Files without an
/// `address` node are skipped.
pub fn saved_hosts() -> Vec<SavedHost> {
    hosts_dir().map(|d| saved_hosts_in(&d)).unwrap_or_default()
}

fn saved_hosts_in(dir: &std::path::Path) -> Vec<SavedHost> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut hosts: Vec<_> = entries
        .filter_map(|e| {
            let path = e.ok()?.path();
            if path.extension()? != "kdl" {
                return None;
            }
            let doc = std::fs::read_to_string(&path).ok()?.parse::<kdl::KdlDocument>().ok()?;
            let address = doc.get("address")?.get(0)?.value().as_string()?.to_string();
            Some(SavedHost { name: path.file_stem()?.to_string_lossy().into_owned(), address })
        })
        .collect();
    hosts.sort_by(|a, b| a.name.cmp(&b.name));
    hosts
}

/// Save `address` as ~/.config/box/hosts/`name`.kdl.
pub fn save_host(name: &str, address: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\']) {
        bail!("{name:?} can't be used as a host name");
    }
    let dir = hosts_dir().context("HOME isn't set")?;
    std::fs::create_dir_all(&dir)?;
    let mut doc = kdl::KdlDocument::new();
    let mut node = kdl::KdlNode::new("address");
    node.push(kdl::KdlEntry::new(address.to_string()));
    doc.nodes_mut().push(node);
    std::fs::write(dir.join(format!("{name}.kdl")), doc.to_string())?;
    Ok(())
}

/// Delete the saved host `name`.
pub fn delete_host(name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\']) {
        bail!("{name:?} isn't a saved host");
    }
    let dir = hosts_dir().context("HOME isn't set")?;
    std::fs::remove_file(dir.join(format!("{name}.kdl")))?;
    Ok(())
}

/// A name for `host` when saving it: the host name without the user or
/// port.
pub fn host_name_suggestion(host: &str) -> String {
    let dest = host.rsplit_once(':').map_or(host, |(d, _)| d);
    dest.rsplit_once('@').map_or(dest, |(_, h)| h).to_string()
}

/// Names of the tabs in `session`'s project that have a pane with
/// `start_suspended true`. Empty for sessions not started from a project.
pub fn start_suspended_tabs(session: &str) -> std::collections::HashSet<String> {
    let Ok(config) = config_path() else { return Default::default() };
    let file = config.with_file_name("sessions").join(format!("{session}.kdl"));
    std::fs::read_to_string(file).map(|s| start_suspended_tabs_in(&s)).unwrap_or_default()
}

fn start_suspended_tabs_in(source: &str) -> std::collections::HashSet<String> {
    fn suspended(doc: &kdl::KdlDocument) -> bool {
        doc.nodes().iter().any(|n| {
            (n.name().value() == "start_suspended" && n.get(0).and_then(|v| v.value().as_bool()) == Some(true))
                || n.children().is_some_and(suspended)
        })
    }
    let Ok(doc) = source.parse::<kdl::KdlDocument>() else { return Default::default() };
    let Some(layout) = doc.get("layout").and_then(|l| l.children()) else { return Default::default() };
    layout
        .nodes()
        .iter()
        .filter(|n| n.name().value() == "tab" && n.children().is_some_and(suspended))
        .filter_map(|n| n.get("name").and_then(|v| v.value().as_string()).map(String::from))
        .collect()
}

/// `source` with box's tab template added, so its tabs get the compact bar
/// other clients need. A layout that sets its own template is left alone.
/// None if it isn't a valid layout.
fn with_tab_bar(source: &str) -> Option<String> {
    let mut doc: kdl::KdlDocument = source.parse().ok()?;
    let layout = doc.get_mut("layout")?;
    let children = layout.ensure_children();
    if children.get("default_tab_template").is_none() {
        let ours: kdl::KdlDocument = LAYOUT.parse().ok()?;
        let template = ours.get("layout")?.children()?.get("default_tab_template")?.clone();
        children.nodes_mut().insert(0, template);
    }
    Some(doc.to_string())
}

/// Kill the attach clients and queries a Box that crashed or was killed
/// left behind. They're reparented to launchd, and the ones talking to a
/// server that has stopped answering never exit, each holding one of its
/// connections open.
pub fn reap_orphans() {
    let Ok(config) = config_path() else { return };
    for pattern in [
        format!("^([^ ]*/)?zellij --config {} ", regex_escape(&config.to_string_lossy())),
        "^([^ ]*/)?zellij --session=.* action list-(clients|tabs|panes) ".to_string(),
    ] {
        let _ = Command::new("pkill").args(["-9", "-P", "1", "-f", "--", &pattern]).status();
    }
}

/// Kill this process's attach clients, so a client stuck on an
/// unresponsive server doesn't outlive Box.
pub fn kill_clients() {
    let Ok(config) = config_path() else { return };
    let pattern = format!("^([^ ]*/)?zellij --config {} ", regex_escape(&config.to_string_lossy()));
    let parent = std::process::id().to_string();
    let _ = Command::new("pkill").args(["-9", "-P", &parent, "-f", "--", &pattern]).status();
}

fn regex_escape(s: &str) -> String {
    s.chars().fold(String::new(), |mut out, c| {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// Command that attaches a client to `session` (creating it if needed).
/// The layout only takes effect for new sessions; existing ones keep theirs.
/// With `project`, a new session is started from that file instead.
/// The name can't follow `--`: zellij reads anything after it as a command
/// to run in the first pane.
pub fn attach_command(session: &str, project: Option<&std::path::Path>) -> Result<Vec<String>> {
    if session.starts_with('-') {
        bail!("can't attach to {session}: session names starting with - can't be passed to zellij attach");
    }
    if let (Some(host), name) = split_key(session) {
        // `-e none` passes `~` through instead of treating it as an ssh
        // escape. Box's config is used once it has been copied over.
        let mut line = vec!["zellij".to_string()];
        if let Some(config) = remote::config_path(&host) {
            line.extend(["--config".into(), shell_quote(&config)]);
        }
        line.extend(["attach".into(), shell_quote(name)]);
        let mut argv = vec!["ssh".to_string(), "-t".into(), "-e".into(), "none".into()];
        argv.extend(ssh_target(&host));
        argv.extend(["--".into(), line.join(" ")]);
        return Ok(argv);
    }
    let config = write_config()?;
    let mut argv = vec![binary().to_string_lossy().into_owned(), "--config".into(), config.to_string_lossy().into_owned()];
    match project {
        Some(path) => {
            let source = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            let kdl = with_tab_bar(&source).with_context(|| format!("{} isn't a valid project", path.display()))?;
            let dir = config.with_file_name("sessions");
            std::fs::create_dir_all(&dir)?;
            let file = dir.join(format!("{session}.kdl"));
            write_if_changed(&file, &kdl)?;
            argv.extend(["--session".into(), session.into(), "--new-session-with-layout".into()]);
            argv.push(file.to_string_lossy().into_owned());
        }
        None => argv.extend(["attach".into(), "--create".into(), session.into()]),
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_passes_session_name_positionally() {
        let cmd = attach_command("fuzzy-harbor", None).unwrap();
        assert_eq!(cmd[cmd.len() - 2..], ["--create", "fuzzy-harbor"]);
        assert!(!cmd.contains(&"--".to_string()));
        assert!(attach_command("-x", None).is_err());
    }

    #[test]
    fn tab_bar_is_added_to_projects() {
        let out = with_tab_bar("layout {\n    tab name=\"a\" focus=true {\n        pane\n    }\n}\n").unwrap();
        assert!(out.contains("compact-bar"));
        assert!(out.contains("tab name=\"a\" focus=true"));
        let doc: kdl::KdlDocument = out.parse().unwrap();
        let first = &doc.get("layout").unwrap().children().unwrap().nodes()[0];
        assert_eq!(first.name().value(), "default_tab_template");

        let own = "layout {\n    default_tab_template {\n        children\n    }\n}\n";
        assert_eq!(with_tab_bar(own).unwrap(), own);
        assert!(with_tab_bar("tab {\n}\n").is_none());
        assert!(with_tab_bar("layout {").is_none());
    }

    #[test]
    fn projects_skip_invalid_files() {
        let dir = std::env::temp_dir().join(format!("box-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.kdl"), "layout {\n}\n").unwrap();
        std::fs::write(dir.join("a.kdl"), "layout {\n    tab\n}\n").unwrap();
        std::fs::write(dir.join("broken.kdl"), "layout {").unwrap();
        std::fs::write(dir.join("notes.txt"), "layout {\n}\n").unwrap();
        let names: Vec<_> = projects_in(&dir).into_iter().map(|l| l.name).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn move_tab_steps_towards_target() {
        let dirs = |from, to| -> Vec<String> { move_tab_actions(7, from, to).into_iter().map(|a| a[3].clone()).collect() };
        assert_eq!(dirs(0, 2), vec!["right", "right"]);
        assert_eq!(dirs(3, 1), vec!["left", "left"]);
        assert!(dirs(1, 1).is_empty());
        assert_eq!(move_tab_actions(7, 0, 1)[0], vec!["move-tab", "--tab-id", "7", "right"]);
    }

    fn pane(id: u64, plugin: Option<&str>, y: usize, rows: usize) -> Pane {
        serde_json::from_value(serde_json::json!({
            "id": id, "tab_id": 0, "title": "", "is_plugin": plugin.is_some(), "is_focused": false,
            "is_floating": false, "is_suppressed": false, "pane_command": null, "pane_cwd": null,
            "plugin_url": plugin, "pane_y": y, "pane_rows": rows, "pane_columns": 80,
        }))
        .unwrap()
    }

    fn tab(panes: Vec<Pane>) -> Tab {
        Tab { id: 0, position: 0, name: String::new(), active: true, panes }
    }

    fn command_pane(id: u64, held: bool) -> Pane {
        let mut p = pane(id, None, 0, 10);
        p.terminal_command = Some("sleep 100".into());
        p.is_held = held;
        p
    }

    #[test]
    fn finds_tabs_that_start_suspended() {
        let source = r#"layout {
    tab name="helix" {
        pane command="hx"
    }
    tab name="next" {
        pane command="zsh" {
            args "-i" "-c" "npm run devserver"
            start_suspended true
        }
    }
    tab name="split" {
        pane split_direction="vertical" {
            pane command="zsh" {
                start_suspended true
            }
        }
    }
    tab name="off" {
        pane command="zsh" {
            start_suspended false
        }
    }
}"#;
        let mut tabs: Vec<_> = start_suspended_tabs_in(source).into_iter().collect();
        tabs.sort();
        assert_eq!(tabs, vec!["next", "split"]);
        assert!(start_suspended_tabs_in("not kdl {").is_empty());
    }

    #[test]
    fn detects_suspended_command_panes() {
        let held: Pane = serde_json::from_value(serde_json::json!({
            "id": 1, "tab_id": 0, "title": "sleep 100", "is_plugin": false, "is_focused": false,
            "is_floating": false, "is_suppressed": false, "pane_command": null, "pane_cwd": null,
            "exited": false, "exit_status": null, "is_held": true, "terminal_command": "sleep 100",
        }))
        .unwrap();
        assert!(held.is_suspended());
        assert!(!pane(0, None, 0, 10).is_command());
        assert!(!tab(vec![pane(0, None, 0, 10)]).is_launcher());

        let t = tab(vec![pane(0, None, 0, 10), command_pane(1, true), command_pane(2, false)]);
        assert!(t.is_launcher() && t.is_suspended());
        assert_eq!(t.resume_actions(), vec![vec!["write", "--pane-id", "terminal_1", "13"]]);
        assert_eq!(t.suspend_actions(), vec![vec!["write", "--pane-id", "terminal_2", "3"]]);

        let running = tab(vec![command_pane(2, false)]);
        assert!(running.is_launcher() && !running.is_suspended());
    }

    #[test]
    fn finds_the_compact_bar_along_the_bottom() {
        let t = tab(vec![pane(0, None, 0, 49), pane(2, Some("compact-bar"), 49, 1)]);
        assert_eq!(t.bottom_bar().map(|p| p.id), Some(2));
        assert_eq!(tab(vec![pane(0, None, 0, 50)]).bottom_bar(), None);
        // A user's own layout with its tab bar at the top is left alone.
        let top = tab(vec![pane(2, Some("compact-bar"), 0, 1), pane(0, None, 1, 49)]);
        assert_eq!(top.bottom_bar(), None);
    }

    fn agent(attention: &str, states: &[&str]) -> Pane {
        let mut p = pane(0, None, 0, 50);
        p.attention.status = attention.into();
        p.program_status = states.iter().map(|s| ProgramStatus { state: (*s).into(), kind: None }).collect();
        p
    }

    #[test]
    fn activity_ranks_agent_panes() {
        assert_eq!(tab(vec![agent("NewOutput", &[])]).activity(), None);
        assert_eq!(tab(vec![agent("Idle", &["Idle"])]).activity(), Some(Activity::Idle));
        assert_eq!(tab(vec![agent("Idle", &["Done"])]).activity(), Some(Activity::Done));
        assert_eq!(tab(vec![agent("Idle", &["Idle"]), agent("Idle", &["done"])]).activity(), Some(Activity::Done));
        assert_eq!(tab(vec![agent("Working", &["Working"])]).activity(), Some(Activity::Working));
        assert_eq!(tab(vec![agent("NeedsYou", &["Idle"])]).activity(), Some(Activity::Blocked));
        assert_eq!(tab(vec![agent("Idle", &["needs_you"])]).activity(), Some(Activity::Blocked));
        assert_eq!(tab(vec![agent("Idle", &["Blocked"])]).activity(), Some(Activity::Blocked));
        assert_eq!(tab(vec![agent("Idle", &["Error"])]).alert(), Some(Alert::Failed));
        let mut question = agent("NeedsYou", &["Blocked"]);
        question.program_status[0].kind = Some("Question".into());
        assert_eq!(tab(vec![question]).alert(), Some(Alert::Question));
        let mixed = tab(vec![agent("Idle", &["Idle"]), agent("Working", &["Working"]), agent("Idle", &[])]);
        assert_eq!(mixed.activity(), Some(Activity::Working));
    }

    #[test]
    fn parses_ssh_addresses() {
        assert_eq!(parse_host("ssh://user@example.com").unwrap(), "user@example.com");
        assert_eq!(parse_host(" user@example.com:2222/ ").unwrap(), "user@example.com:2222");
        assert_eq!(parse_host("pi").unwrap(), "pi");
        for bad in ["", "ssh://", "-oProxyCommand=x", "henry@", "a b", "h:0", "h:99999", "h:x", "h/path", "h;rm"] {
            assert!(parse_host(bad).is_err(), "{bad}");
        }
        let args = ssh_target("user@example.com:2222");
        assert_eq!(args[args.len() - 3..], ["-p", "2222", "user@example.com"]);
        assert_eq!(ssh_target("pi").last().unwrap(), "pi");
    }

    #[test]
    fn remembered_remote_sessions_round_trip() {
        let sessions = vec![("user@example.com:2222".to_string(), "amber-river".to_string()), ("box-sprite".into(), "a \"b\"".into())];
        assert_eq!(parse_remote_sessions(&serialize_remote_sessions(&sessions)), sessions);
        assert!(parse_remote_sessions("nonsense {").is_empty());
    }

    #[test]
    fn remote_sessions_run_over_ssh() {
        set_hosts(vec!["user@example.com".into()]);
        assert_eq!(split_key("user@example.com:work"), (Some("user@example.com".into()), "work"));
        assert_eq!(split_key("work"), (None, "work"));
        let (mut cmd, name) = zellij_for("user@example.com:it's");
        cmd.env("ZELLIJ_PANE_ID", "3").arg(session_flag(name)).args(["action", "list-tabs"]);
        let (ssh, remote) = resolve(&cmd);
        assert!(remote);
        assert_eq!(ssh.get_program(), "ssh");
        let args: Vec<_> = ssh.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args[args.len() - 3..],
            ["user@example.com", "--", "env ZELLIJ_PANE_ID=3 zellij '--session=it'\\''s' action list-tabs"]
        );
        let argv = attach_command("user@example.com:work", None).unwrap();
        assert_eq!((argv[0].as_str(), argv.last().unwrap().as_str()), ("ssh", "zellij attach work"));
        set_hosts(vec![]);
        assert!(!resolve(&zellij_for("user@example.com:work").0).1);
    }

    #[test]
    fn exited_sessions_are_skipped_by_status_not_name() {
        let out = "work [Created 1h ago] (current)\n\
                   EXITED-notes [Created 2h ago]\n\
                   old [Created 3h ago] (EXITED - attach to resurrect)\n";
        assert_eq!(running_sessions(out), ["work", "EXITED-notes"]);
    }
}
