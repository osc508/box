//! A history search like the spec's worked example (§15), for trying a
//! terminal's OSC 508 support by ear.
//!
//!     cargo run -p osc508 --example demo
//!
//! Type to filter, ↑ ↓ to move, Enter to choose, Ctrl-C to quit. The last
//! line says whether the terminal supports OSC 508, and what has gone back
//! and forth. Inside zellij, that needs the OSC 508 zellij.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::Duration;

use osc508::inband::encode;
use serde_json::{Value, json};

const HISTORY: [&str; 8] = [
    "cargo build --release",
    "cargo test",
    "cargo fmt",
    "git status",
    "git commit --amend",
    "ls -la",
    "ssh darkstar",
    "brew upgrade",
];
const ROOT: u32 = 1;
const SEARCH: u32 = 2;
const STATUS: u32 = 3;
const RESULTS: u32 = 4;
const FIRST_RESULT: u32 = 10;

enum Input {
    Key(Key),
    /// DECRPM for mode 2508.
    Supported(bool),
    /// DA1: anything unanswered by now won't be.
    Fence,
    /// With the session key, if the terminal gives one (§6.2).
    Capabilities(Option<String>),
    Demand,
    Idle,
    Action { node: u32, name: String, data: Value },
}

enum Key {
    Char(char),
    Backspace,
    Up,
    Down,
    Enter,
    Quit,
}

struct Parser(mpsc::Sender<Input>);

impl vte::Perform for Parser {
    fn print(&mut self, c: char) {
        let _ = self.0.send(Input::Key(if c == '\x7f' { Key::Backspace } else { Key::Char(c) }));
    }

    fn execute(&mut self, byte: u8) {
        let key = match byte {
            b'\r' => Key::Enter,
            3 => Key::Quit,
            8 => Key::Backspace,
            _ => return,
        };
        let _ = self.0.send(Input::Key(key));
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], _: bool, action: char) {
        let p: Vec<u16> = params.iter().map(|p| p[0]).collect();
        let input = match (intermediates, action, &p[..]) {
            (b"", 'A', _) => Input::Key(Key::Up),
            (b"", 'B', _) => Input::Key(Key::Down),
            (b"?$", 'y', [2508, state, ..]) => Input::Supported(*state == 1 || *state == 2),
            (b"?", 'c', _) => Input::Fence,
            (b"?", 'y', [508, 1, _, _, _, _, _, a, b, c, ..]) if *a > 0 && *b > 0 && *c > 0 => Input::Capabilities(Some(format!("{a}.{b}.{c}"))),
            (b"?", 'y', [508, 1, ..]) => Input::Capabilities(None),
            (b"?", 'y', [508, 2, ..]) => Input::Demand,
            (b"?", 'y', [508, 3]) => Input::Idle,
            (b"?", 'y', [508, 4, hi, lo, code, ..]) => {
                let name = osc508::session::NUMERIC_ACTIONS.iter().find(|(_, c)| c == code).map_or("custom", |(n, _)| n);
                Input::Action { node: u32::from(*hi) << 16 | u32::from(*lo), name: name.into(), data: Value::Null }
            }
            _ => return,
        };
        let _ = self.0.send(input);
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        let [b"508", args, payload] = params else { return };
        let args = String::from_utf8_lossy(args).into_owned();
        let get = |key: &str| args.split(':').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_string());
        let (Some(node), Some(name)) = (get("node").and_then(|n| n.parse().ok()), get("do")) else { return };
        let data = osc508::inband::decode(payload).and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        let _ = self.0.send(Input::Action { node, name, data });
    }
}

struct App {
    query: String,
    selected: usize,
    chosen: Option<String>,
    /// Whether the terminal supports OSC 508.
    supported: bool,
    demanded: bool,
    /// What the terminal wants back in every sequence.
    key: Option<String>,
    seq: u64,
    /// The nodes as last sent, to send only what changes.
    sent: BTreeMap<u32, Value>,
    heard: String,
}

impl App {
    fn results(&self) -> Vec<(usize, &'static str)> {
        HISTORY.iter().copied().enumerate().filter(|(_, h)| h.contains(&self.query)).collect()
    }

    fn nodes(&self) -> BTreeMap<u32, Value> {
        let results = self.results();
        let caret = self.query.chars().count();
        let ids: Vec<u32> = results.iter().map(|(i, _)| FIRST_RESULT + *i as u32).collect();
        let mut nodes = vec![
            json!({"id": ROOT, "role": "group", "label": "Search history", "children": [SEARCH, STATUS, RESULTS]}),
            json!({"id": SEARCH, "role": "searchbox", "label": "Search", "value": self.query, "actions": ["set_value"],
                "sel": {"anchor": caret, "focus": caret}, "bounds": [0, 0, 60, 1]}),
            json!({"id": STATUS, "role": "status", "value": format!("{} results", results.len()), "bounds": [0, 1, 60, 1]}),
            json!({"id": RESULTS, "role": "listbox", "label": "Results", "children": ids, "bounds": [0, 2, 60, results.len()]}),
        ];
        for (row, (i, text)) in results.iter().enumerate() {
            nodes.push(json!({"id": FIRST_RESULT + *i as u32, "role": "option", "label": text, "selected": row == self.selected,
                "pos": row + 1, "size": results.len(), "actions": ["click", "focus"], "bounds": [0, row + 2, 60, 1]}));
        }
        nodes.into_iter().map(|n| (n["id"].as_u64().unwrap() as u32, n)).collect()
    }

    fn draw(&mut self) {
        let mut out = String::from("\x1b[?2026h\x1b[H\x1b[2J");
        out += &format!("> {}\r\n{} results\r\n", self.query, self.results().len());
        for (row, (_, text)) in self.results().iter().enumerate() {
            out += &if row == self.selected { format!("\x1b[7m {text} \x1b[0m\r\n") } else { format!(" {text}\r\n") };
        }
        if let Some(chosen) = &self.chosen {
            out += &format!("\r\nran: {chosen}\r\n");
        }
        let transport = if self.supported { "OSC 508" } else { "no OSC 508 support found" };
        let state = if self.demanded { "demanded" } else { "idle" };
        out += &format!("\r\n\x1b[2m{transport}, {state}, seq {}, last heard: {}\x1b[0m\x1b[1;{}H", self.seq, self.heard, self.query.chars().count() + 3);
        if let Some(update) = self.update().filter(|_| self.supported) {
            out += &osc("update", self.seq, self.key.as_deref(), &update);
        }
        out += "\x1b[?2026l";
        print(&out);
    }

    /// What changed since the last update, or everything if nothing has
    /// been sent since the last `demand`.
    fn update(&mut self) -> Option<Value> {
        if !self.demanded {
            return None;
        }
        let nodes = self.nodes();
        let full = self.sent.is_empty();
        let changed: Vec<_> = nodes.iter().filter(|(id, n)| self.sent.get(id) != Some(n)).map(|(_, n)| n.clone()).collect();
        if changed.is_empty() {
            return None;
        }
        self.seq += 1;
        let focus = self.results().get(self.selected).map_or(SEARCH, |(i, _)| FIRST_RESULT + *i as u32);
        let mut update = json!({"seq": self.seq, "focus": focus, "nodes": changed});
        if full {
            update["full"] = true.into();
            update["root"] = ROOT.into();
            update["name"] = "demo".into();
        }
        self.sent = nodes;
        Some(update)
    }

    fn choose(&mut self) {
        let Some((_, text)) = self.results().get(self.selected).copied() else { return };
        self.chosen = Some(text.into());
        let message = json!({"text": format!("Ran {text}"), "priority": "assertive"});
        if self.supported {
            print(&osc("announce", self.seq, self.key.as_deref(), &message));
        }
    }

    /// False to quit.
    fn handle(&mut self, input: Input) -> bool {
        match input {
            Input::Key(Key::Quit) => return false,
            Input::Key(Key::Char(c)) => {
                self.query.push(c);
                self.selected = 0;
            }
            Input::Key(Key::Backspace) => {
                self.query.pop();
                self.selected = 0;
            }
            Input::Key(Key::Up) => self.selected = self.selected.saturating_sub(1),
            Input::Key(Key::Down) => self.selected = (self.selected + 1).min(self.results().len().saturating_sub(1)),
            Input::Key(Key::Enter) => self.choose(),
            Input::Supported(_) | Input::Fence => {}
            Input::Capabilities(key) => {
                self.key = key;
                self.heard = "capabilities".into();
            }
            Input::Demand => {
                self.demanded = true;
                self.sent.clear();
                self.heard = "demand".into();
            }
            Input::Idle => {
                self.demanded = false;
                self.heard = "idle".into();
            }
            Input::Action { node, name, data } => {
                self.heard = format!("{name} on {node}");
                let row = self.results().iter().position(|(i, _)| FIRST_RESULT + *i as u32 == node);
                match (name.as_str(), row) {
                    ("focus", Some(row)) => self.selected = row,
                    ("click", Some(row)) => {
                        self.selected = row;
                        self.choose();
                    }
                    ("set_value", None) if node == SEARCH => {
                        self.query = data["value"].as_str().unwrap_or_default().into();
                        self.selected = 0;
                    }
                    _ => {}
                }
            }
        }
        true
    }
}

/// `payload` as one OSC 508 message, in as many chunks as it takes.
fn osc(kind: &str, id: u64, key: Option<&str>, payload: &Value) -> String {
    let key = key.map_or(String::new(), |k| format!(":k={k}"));
    let full = if payload["full"] == true { ":f=1" } else { "" };
    let payload = encode(payload.to_string().as_bytes());
    let chunks: Vec<_> = payload.as_bytes().chunks(4000).collect();
    let last = chunks.len() - 1;
    let chunk = |(n, c): (usize, &&[u8])| {
        let more = if n < last { ":m=1" } else { "" };
        format!("\x1b]508;t={kind}{full}{key}:i={id}:n={n}{more};{}\x1b\\", std::str::from_utf8(c).unwrap())
    };
    chunks.iter().enumerate().map(chunk).collect()
}

fn print(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// Puts the terminal in raw mode until dropped.
struct Raw(libc::termios);

impl Raw {
    fn new() -> Option<Self> {
        unsafe {
            let mut old = std::mem::zeroed();
            if libc::tcgetattr(0, &mut old) != 0 {
                return None;
            }
            let mut raw = old;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            Some(Self(old))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

/// Waits for the answer to DA1, or a second, whichever comes first.
fn fence(rx: &mpsc::Receiver<Input>) -> Vec<Input> {
    let mut other = vec![];
    print("\x1b[c");
    while let Ok(input) = rx.recv_timeout(Duration::from_secs(1)) {
        match input {
            Input::Fence => break,
            input => other.push(input),
        }
    }
    other
}

fn main() {
    let Some(_raw) = Raw::new() else {
        eprintln!("demo needs a terminal");
        return;
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut parser, mut perform) = (vte::Parser::new(), Parser(tx));
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = std::io::stdin().read(&mut buf) {
            parser.advance(&mut perform, &buf[..n]);
        }
        let _ = perform.0.send(Input::Key(Key::Quit));
    });

    print("\x1b[?1049h\x1b[?2508$p");
    let supported = fence(&rx).into_iter().any(|i| matches!(i, Input::Supported(true)));
    if supported {
        print("\x1b[?2508h\x1b[?2509h\x1b[?2510h");
    }

    let mut app = App {
        query: String::new(),
        selected: 0,
        chosen: None,
        supported,
        demanded: false,
        key: None,
        seq: 0,
        sent: BTreeMap::new(),
        heard: "nothing".into(),
    };
    app.draw();
    while let Ok(input) = rx.recv() {
        if !app.handle(input) {
            break;
        }
        app.draw();
    }
    if supported {
        // Drop whatever the terminal sent for the session before the
        // shell gets the input back (§6.6).
        print("\x1b[?2508l");
        fence(&rx);
    }
    print("\x1b[?1049l");
}
