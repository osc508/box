//! One program's session (§6).

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::tree::{Live, Reject, Tree, Update, clean_text};
use crate::{CHUNK_BYTES, FLAGS, MAX_NODES, MESSAGE_BYTES, VERSION};

/// How long to wait for the full update a `demand` asks for before
/// asking again. Doubles each time, up to the maximum (§8.4).
const DEMAND_RETRY: Duration = Duration::from_secs(2);
const MAX_DEMAND_RETRY: Duration = Duration::from_secs(60);
/// How long to leave a program that sent a bad full update before asking
/// for another, and how many times to in one session.
const BAD_TREE_RETRY: Duration = Duration::from_secs(10);
const BAD_TREE_TRIES: usize = 3;
/// The most announcements passed on per second. Later ones replace the
/// last one waiting.
const ANNOUNCEMENTS_PER_SECOND: usize = 4;
const MAX_LOG: usize = 64;

/// A message from the program, reassembled and decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// JSON, as in §8.1. `full` is what the sequence said (§3.1), and the
    /// JSON must agree.
    Update { json: Vec<u8>, full: bool },
    Clear,
    /// JSON, as in §4.
    Announce(Vec<u8>),
}

/// An action a consumer asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// One of the standard numeric actions, by name.
    Standard(&'static str),
    Custom(u16),
    SetValue(String),
    SetNumber(f64),
    /// Code points into the node's value.
    SetSelection { anchor: usize, focus: usize },
}

/// The standard actions sent as numbers, and their codes (§9.1).
pub const NUMERIC_ACTIONS: [(&str, u16); 11] = [
    ("click", 1),
    ("focus", 2),
    ("expand", 3),
    ("collapse", 4),
    ("increment", 5),
    ("decrement", 6),
    ("scroll_into_view", 7),
    ("scroll_up", 8),
    ("scroll_down", 9),
    ("show_context_menu", 10),
    ("dismiss", 11),
];
const CUSTOM: u16 = 12;
/// The standard actions sent as text.
pub const TEXT_ACTIONS: [&str; 2] = ["set_value", "set_selection"];

/// Tells the program that started a session from text that is only printed,
/// such as a file or a log. It's sent to the program with the
/// capabilities, where printed text can't see it, and every sequence has
/// to repeat it (§6.2). Its `Debug` hides it, so it can't end up in a log.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Key([u16; 3]);

impl Key {
    /// None if a part is 0, because an empty parameter counts as 0 (§5).
    pub fn new(parts: [u16; 3]) -> Option<Self> {
        (!parts.contains(&0)).then_some(Self(parts))
    }

    /// None if the system has no randomness to give.
    fn random() -> Option<Self> {
        loop {
            let mut bytes = [0; 6];
            getrandom::fill(&mut bytes).ok()?;
            let part = |at| u16::from_ne_bytes([bytes[at], bytes[at + 1]]);
            if let Some(key) = Self::new([part(0), part(2), part(4)]) {
                return Some(key);
            }
        }
    }

    /// Whether `text` is this key, written exactly as it should be.
    fn matches(&self, text: &str) -> bool {
        let [a, b, c] = self.0;
        format!("{a}.{b}.{c}") == text
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(hidden)")
    }
}

/// A message to the program (§5).
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Capabilities(Key),
    /// Asks for a full tree. True when resynchronising after a rejected
    /// update (reason 1), false when a consumer starts wanting trees (§5).
    Demand(bool),
    Idle,
    Action { node: u32, request: Request },
}

impl Reply {
    /// As escape sequences (§3.2, §9.3).
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::Capabilities(Key([a, b, c])) => {
                let (chunk, message) = (CHUNK_BYTES / 1024, MESSAGE_BYTES / 1024);
                format!("\x1b[?508;1;{VERSION};{chunk};{message};{MAX_NODES};{FLAGS};{a};{b};{c}y").into_bytes()
            }
            Self::Demand(false) => b"\x1b[?508;2y".to_vec(),
            Self::Demand(true) => b"\x1b[?508;2;1y".to_vec(),
            Self::Idle => b"\x1b[?508;3y".to_vec(),
            Self::Action { node, request } => {
                let (hi, lo) = (node >> 16, node & 0xffff);
                match request {
                    Request::Custom(id) => format!("\x1b[?508;4;{hi};{lo};{CUSTOM};{id}y").into_bytes(),
                    Request::Standard(name) => match NUMERIC_ACTIONS.iter().find(|(n, _)| n == name) {
                        Some((_, code)) => format!("\x1b[?508;4;{hi};{lo};{code}y").into_bytes(),
                        None => vec![],
                    },
                    _ => {
                        let data = crate::inband::encode(request.data().to_string().as_bytes());
                        format!("\x1b]508;t=action:node={node}:do={};{data}\x1b\\", request.name()).into_bytes()
                    }
                }
            }
        }
    }
}

impl Request {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Standard(name) => name,
            Self::Custom(_) => "custom",
            Self::SetValue(_) | Self::SetNumber(_) => "set_value",
            Self::SetSelection { .. } => "set_selection",
        }
    }

    fn data(&self) -> Value {
        match self {
            Self::Standard(_) => Value::Null,
            Self::Custom(id) => json!({"id": id}),
            Self::SetValue(value) => json!({"value": value}),
            Self::SetNumber(num) => json!({"num": num}),
            Self::SetSelection { anchor, focus } => json!({"anchor": anchor, "focus": focus}),
        }
    }

    fn is_text(&self) -> bool {
        matches!(self, Self::SetValue(_) | Self::SetNumber(_) | Self::SetSelection { .. })
    }
}

/// Something to say that has no node (§4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub text: String,
    pub assertive: bool,
}

/// Which actions the program can be sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accepts {
    pub numeric: bool,
    pub text: bool,
}

impl Accepts {
    pub fn takes(&self, request: &Request) -> bool {
        if request.is_text() { self.text } else { self.numeric }
    }
}

/// Waiting for a full update. Incremental ones are ignored meanwhile, so
/// those already on their way don't each ask for another full tree.
#[derive(Debug)]
struct Waiting {
    /// When to send `demand` again, if ever.
    retry: Option<Instant>,
    delay: Duration,
    /// The reason to give when asking again.
    resync: bool,
}

#[derive(Debug, Default)]
pub struct Session {
    enabled: bool,
    /// What every sequence has to repeat. New for each session.
    key: Option<Key>,
    fixed_key: Option<Key>,
    accepts: Accepts,
    /// Whether a consumer is attached.
    wanted: bool,
    tree: Option<Arc<Tree>>,
    waiting: Option<Waiting>,
    bad_trees: usize,
    replies: Vec<Reply>,
    announcements: Vec<Announcement>,
    announced: Vec<Instant>,
    log: Vec<String>,
}

impl Session {
    /// Starts a session, replacing any the last program left behind. The
    /// action modes start off, so a program never gets an OSC because a
    /// crashed one asked for them. Every session gets a new key, also if
    /// the mode was already set, and without one there's no session.
    pub fn enable(&mut self, now: Instant) {
        self.end();
        let Some(key) = self.fixed_key.or_else(Key::random) else {
            self.note("no randomness for a key");
            return;
        };
        self.enabled = true;
        self.key = Some(key);
        self.note("enable");
        self.replies.push(Reply::Capabilities(key));
        if self.wanted {
            self.demand(DEMAND_RETRY, now, false);
        }
    }

    /// Ends the session and drops the tree. The program isn't told: it has
    /// usually gone, and a shell would take a reply for typing (§6.5).
    pub fn end(&mut self) {
        if self.enabled {
            self.note("end");
        }
        self.enabled = false;
        self.key = None;
        self.accepts = Accepts::default();
        self.tree = None;
        self.waiting = None;
        self.bad_trees = 0;
        self.replies.clear();
        self.announcements.clear();
    }

    /// Uses the same key for every session. Only for tests, which have to
    /// know it.
    pub fn fix_key(&mut self, key: Key) {
        self.fixed_key = Some(key);
    }

    /// Whether `text` is the session's key.
    pub fn has_key(&self, text: &str) -> bool {
        self.key.is_some_and(|key| key.matches(text))
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn accepts(&self) -> Accepts {
        self.accepts
    }

    /// Ignored outside a session.
    pub fn set_accepts(&mut self, accepts: Accepts) {
        if self.enabled {
            self.accepts = accepts;
        }
    }

    /// Says whether any consumer wants trees, sending `demand` or `idle`
    /// when that changes.
    pub fn set_wanted(&mut self, wanted: bool, now: Instant) {
        if self.wanted == wanted {
            return;
        }
        self.wanted = wanted;
        if !self.enabled {
            return;
        }
        if wanted {
            self.demand(DEMAND_RETRY, now, false);
        } else {
            self.waiting = None;
            self.note("idle");
            self.replies.push(Reply::Idle);
        }
    }

    fn demand(&mut self, delay: Duration, now: Instant, resync: bool) {
        self.waiting = Some(Waiting { retry: Some(now + delay), delay, resync });
        self.note(if resync { "demand (resync)" } else { "demand" });
        self.replies.push(Reply::Demand(resync));
    }

    /// Asks again for a full update that's overdue. Call every second or so.
    pub fn poll(&mut self, now: Instant) {
        if let Some(Waiting { retry: Some(at), delay, resync }) = self.waiting
            && now >= at
        {
            self.demand((delay * 2).min(MAX_DEMAND_RETRY), now, resync);
        }
    }

    /// Part of a full update has arrived, so it isn't overdue yet. If the
    /// rest never comes, the retry still does.
    pub fn arriving(&mut self, now: Instant) {
        if let Some(Waiting { retry: Some(at), .. }) = &mut self.waiting {
            *at = (*at).max(now + DEMAND_RETRY);
        }
    }

    pub fn message(&mut self, message: Message, now: Instant) {
        if !self.enabled {
            return;
        }
        match message {
            Message::Update { json, full } => self.update(&json, full, now),
            Message::Clear => {
                self.note("clear");
                self.tree = None;
                self.waiting = None;
            }
            Message::Announce(json) => self.announce(&json, now),
        }
    }

    fn update(&mut self, json: &[u8], flagged: bool, now: Instant) {
        let update = Update::parse(json);
        if let Err(why @ Reject::Incomplete { .. }) = &update {
            // As if it never came: the tree stays, and so does the retry.
            self.note(format!("discarded update: {why}"));
            return;
        }
        let full = update.as_ref().map_or(flagged, |u| u.full);
        if flagged != full {
            self.note("rejected update: f doesn't match full");
            return;
        }
        // Until the full update comes, only a full one can be used.
        if !full && self.waiting.is_some() {
            return;
        }
        let result = update.and_then(|u| Tree::apply(self.tree.as_deref(), u));
        match result {
            Ok(tree) => {
                if full {
                    self.note(format!("full update seq {}, {} nodes", tree.seq, tree.nodes.len()));
                    self.waiting = None;
                }
                self.tree = Some(Arc::new(tree));
            }
            Err(why) => {
                self.note(format!("rejected update: {why}"));
                if full {
                    // Asking again at once would only get the same tree
                    // back, forever.
                    self.tree = None;
                    self.bad_trees += 1;
                    let retry = (self.wanted && self.bad_trees <= BAD_TREE_TRIES).then(|| now + BAD_TREE_RETRY);
                    self.waiting = Some(Waiting { retry, delay: BAD_TREE_RETRY, resync: true });
                } else if self.wanted && self.waiting.is_none() {
                    self.demand(DEMAND_RETRY, now, true);
                }
            }
        }
    }

    fn announce(&mut self, json: &[u8], now: Instant) {
        let read = |from: Map<String, Value>| {
            let text = clean_text(from.get("text")?.as_str()?.to_owned())?;
            Some((text, from.get("priority").and_then(Live::parse)))
        };
        let Some((text, priority)) = serde_json::from_slice(json).ok().and_then(read) else {
            self.note("rejected announcement");
            return;
        };
        let announcement = Announcement { text, assertive: priority == Some(Live::Assertive) };
        self.announced.retain(|at| now.duration_since(*at) < Duration::from_secs(1));
        if self.announced.len() < ANNOUNCEMENTS_PER_SECOND {
            self.announced.push(now);
            self.announcements.push(announcement);
        } else if let Some(last) = self.announcements.last_mut() {
            *last = announcement;
        }
    }

    /// The program's tree, if a consumer should see one.
    pub fn tree(&self) -> Option<Arc<Tree>> {
        self.tree.clone()
    }

    /// Whether the tree has the node, and the node lists the action.
    pub fn lists(&self, node: u32, request: &Request) -> bool {
        let Some(target) = self.tree.as_ref().and_then(|t| t.nodes.get(&node)) else { return false };
        match request {
            Request::Custom(id) => target.custom_actions.iter().any(|a| a.id == *id),
            r => target.accepts(r.name()),
        }
    }

    /// Passes on an action, if the node still exists, lists it, and the
    /// program can receive it (§9).
    pub fn act(&mut self, node: u32, request: Request) -> bool {
        self.lists(node, &request) && self.deliver(node, request)
    }

    /// Sends an action already checked with `lists`, which may have been
    /// against another connection's tree.
    pub fn deliver(&mut self, node: u32, request: Request) -> bool {
        if !self.accepts.takes(&request) {
            return false;
        }
        self.note(format!("action {} on node {node}", request.name()));
        self.replies.push(Reply::Action { node, request });
        true
    }

    pub fn take_replies(&mut self) -> Vec<Reply> {
        std::mem::take(&mut self.replies)
    }

    pub fn take_announcements(&mut self) -> Vec<Announcement> {
        std::mem::take(&mut self.announcements)
    }

    fn note(&mut self, line: impl Into<String>) {
        if self.log.len() < MAX_LOG {
            self.log.push(line.into());
        }
    }

    /// What has happened since the last call, without any tree content.
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"{"full":true,"seq":1,"root":1,"focus":2,"name":"t","nodes":[
        {"id":1,"role":"group","children":[2,65538]},
        {"id":2,"role":"textbox","value":"x","actions":["click","set_value"]},
        {"id":65538,"role":"button","custom_actions":[{"id":3,"label":"Stage"}]}]}"#;

    fn update(s: &mut Session, json: &str, now: Instant) {
        let full = json.starts_with(r#"{"full":true"#);
        s.message(Message::Update { json: json.into(), full }, now);
    }

    fn started(now: Instant) -> Session {
        let mut s = Session::default();
        s.set_wanted(true, now);
        s.enable(now);
        assert_eq!(s.take_replies(), [Reply::Capabilities(s.key.unwrap()), Reply::Demand(false)]);
        update(&mut s, FULL, now);
        s
    }

    #[test]
    fn nothing_happens_before_enable() {
        let now = Instant::now();
        let mut s = Session::default();
        update(&mut s, FULL, now);
        s.set_wanted(true, now);
        assert!(s.tree().is_none() && s.take_replies().is_empty());
    }

    #[test]
    fn consumers_coming_and_going_send_demand_and_idle() {
        let now = Instant::now();
        let mut s = Session::default();
        s.enable(now);
        assert_eq!(s.take_replies(), [Reply::Capabilities(s.key.unwrap())]);
        s.set_wanted(true, now);
        s.set_wanted(true, now);
        s.set_wanted(false, now);
        assert_eq!(s.take_replies(), [Reply::Demand(false), Reply::Idle]);
    }

    #[test]
    fn a_gap_asks_once_then_recovers_with_a_full_update() {
        let now = Instant::now();
        let mut s = started(now);
        for seq in [3, 4, 5] {
            update(&mut s, &format!(r#"{{"seq":{seq}}}"#), now);
        }
        assert_eq!(s.take_replies(), [Reply::Demand(true)]);
        assert_eq!(s.tree().unwrap().seq, 1);
        // The answer got lost, so it's asked for again, less and less often.
        let mut asked = vec![];
        for second in 0..200 {
            s.poll(now + Duration::from_secs(second));
            asked.extend(s.take_replies().iter().map(|_| second));
        }
        assert_eq!(asked, [2, 6, 14, 30, 62, 122, 182]);
        update(&mut s, &FULL.replace("\"seq\":1", "\"seq\":7"), now);
        update(&mut s, r#"{"seq":8}"#, now);
        assert!(s.take_replies().is_empty());
        assert_eq!(s.tree().unwrap().seq, 8);
    }

    #[test]
    fn a_bad_full_update_does_not_loop() {
        let now = Instant::now();
        let mut s = started(now);
        let bad = r#"{"full":true,"seq":2,"root":1,"focus":1,"name":"t","nodes":[]}"#;
        update(&mut s, bad, now);
        update(&mut s, r#"{"seq":3}"#, now);
        assert!(s.tree().is_none() && s.take_replies().is_empty());
        // A program that answers every time with the same tree.
        let mut asked = vec![];
        for second in 0..600 {
            let now = now + Duration::from_secs(second);
            s.poll(now);
            if !s.take_replies().is_empty() {
                asked.push(second);
                update(&mut s, bad, now);
            }
        }
        assert_eq!(asked, [10, 20, 30]);
        update(&mut s, FULL, now);
        assert!(s.tree().is_some());
    }

    #[test]
    fn a_slow_answer_is_not_asked_for_again() {
        let now = Instant::now();
        let mut s = started(now);
        update(&mut s, r#"{"seq":9}"#, now);
        s.take_replies();
        let later = |ms| now + Duration::from_millis(ms);
        s.arriving(later(1900));
        s.poll(later(2500));
        assert!(s.take_replies().is_empty());
        s.poll(later(4000));
        assert_eq!(s.take_replies(), [Reply::Demand(true)]);
    }

    #[test]
    fn nothing_is_sent_once_a_session_ends() {
        let now = Instant::now();
        let mut s = Session::default();
        s.set_wanted(true, now);
        s.enable(now);
        s.end();
        s.poll(now + Duration::from_secs(9));
        assert!(s.take_replies().is_empty());
    }

    #[test]
    fn actions_need_a_listing_node_and_a_willing_program() {
        let mut s = started(Instant::now());
        assert!(!s.act(2, Request::Standard("click")));
        s.set_accepts(Accepts { numeric: true, text: false });
        assert!(s.act(2, Request::Standard("click")));
        assert!(s.act(65538, Request::Custom(3)));
        assert!(!s.act(65538, Request::Standard("click")));
        assert!(!s.act(9, Request::Standard("click")));
        assert!(!s.act(2, Request::SetValue("y".into())));
        let sent: Vec<_> = s.take_replies().iter().map(|r| String::from_utf8(r.to_bytes()).unwrap()).collect();
        assert_eq!(sent, ["\x1b[?508;4;0;2;1y", "\x1b[?508;4;1;2;12;3y"]);
    }

    #[test]
    fn text_actions_are_encoded_as_osc() {
        let action = Reply::Action { node: 2, request: Request::SetValue("cargo t".into()) };
        // The example in §9.3.
        assert_eq!(action.to_bytes(), b"\x1b]508;t=action:node=2:do=set_value;eyJ2YWx1ZSI6ImNhcmdvIHQifQ==\x1b\\");
    }

    #[test]
    fn a_new_session_starts_clean() {
        let now = Instant::now();
        let mut s = started(now);
        s.set_accepts(Accepts { numeric: true, text: true });
        s.enable(now);
        assert!(s.tree().is_none());
        assert_eq!(s.accepts(), Accepts::default());
    }

    #[test]
    fn every_session_has_its_own_key() {
        let now = Instant::now();
        let mut s = started(now);
        let old = s.key.unwrap();
        s.enable(now);
        assert!(s.key.unwrap() != old);
        assert_eq!(format!("{old:?}"), "Key(hidden)");
        s.end();
        assert!(!s.has_key("") && !s.has_key("0.0.0"));

        s.fix_key(Key::new([1, 65535, 20]).unwrap());
        s.enable(now);
        assert!(s.has_key("1.65535.20"));
        for wrong in ["", "1.65535", "1.65535.2", "1.65535.20.1", "01.65535.20", "+1.65535.20", "1;65535;20"] {
            assert!(!s.has_key(wrong), "{wrong}");
        }
        assert_eq!(s.take_replies()[0].to_bytes(), b"\x1b[?508;1;1;4;1024;10000;7;1;65535;20y");
        assert!(Key::new([1, 0, 3]).is_none());
    }

    #[test]
    fn announcements_are_limited_and_the_last_one_wins() {
        let now = Instant::now();
        let mut s = started(now);
        for i in 0..9 {
            s.message(Message::Announce(format!(r#"{{"text":"{i}","priority":"assertive"}}"#).into()), now);
        }
        let texts: Vec<_> = s.take_announcements().into_iter().map(|a| a.text).collect();
        assert_eq!(texts, ["0", "1", "2", "8"]);
    }

    #[test]
    fn logs_never_carry_content() {
        let now = Instant::now();
        let mut s = started(now);
        update(&mut s, r#"{"seq":2,"nodes":[{"id":2,"role":"textbox","value":"hunter2","checked":"hunter2"}]}"#, now);
        update(&mut s, &FULL.replace("\"x\"", "\"hunter2\\u0007\""), now);
        let log = s.take_log().join("\n");
        assert!(log.contains("rejected") && !log.contains("hunter2"), "{log}");
    }
}
