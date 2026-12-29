//! The in-band transport (§3): OSC 508 and DEC modes over the pty.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;

use crate::session::{Accepts, Message, Session};
use crate::{CHUNK_BYTES, MESSAGE_BYTES, MODE, MODE_ACTIONS, MODE_TEXT_ACTIONS};

/// The longest gap between one chunk and the next.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(1);
/// As much as the terminal itself holds back in synchronised output.
const MAX_HELD_BYTES: usize = 2 * 1024 * 1024;

const DECODER: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// A chunk's number. Rust's own parser would also take a sign (§3.1).
fn digits(text: &str) -> Option<u32> {
    text.bytes().all(|b| b.is_ascii_digit()).then(|| text.parse().ok())?
}

/// The session key that a sequence's params give, or nothing.
fn key(params: &str) -> &str {
    params.split(':').rev().find_map(|p| p.strip_prefix("k=")).unwrap_or_default()
}

pub fn decode(base64: &[u8]) -> Option<Vec<u8>> {
    DECODER.decode(base64).ok()
}

/// Something in the output stream that matters to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A DEC private mode was set or reset, if it's one of ours.
    Mode(u16, bool),
    /// DECRQM for a DEC private mode.
    Query(u16),
    /// One OSC 508 sequence: its length from ESC to ST, params and payload.
    Osc { len: usize, params: String, payload: Vec<u8> },
    AltScreen(bool),
    /// DEC mode 2026.
    Sync(bool),
    /// RIS, DECSTR, or an OSC 133 prompt or command end: whatever was
    /// running has gone.
    Gone,
}

/// Finds [`Event`]s in a program's output.
#[derive(Default)]
pub struct Scanner {
    parser: vte::Parser,
    found: Found,
}

#[derive(Default)]
struct Found(Vec<Event>);

impl Scanner {
    /// Reads up to and including the next sequence that matters, and
    /// returns how many bytes that was and what it meant.
    pub fn next(&mut self, bytes: &[u8]) -> (usize, Vec<Event>) {
        let n = self.parser.advance_until_terminated(&mut self.found, bytes);
        (n, std::mem::take(&mut self.found.0))
    }
}

impl vte::Perform for Found {
    fn terminated(&self) -> bool {
        !self.0.is_empty()
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        match params {
            [b"508", args, rest @ ..] => {
                let separators = params.len() - 1;
                let len = 2 + params.iter().map(|p| p.len()).sum::<usize>() + separators + if bell_terminated { 1 } else { 2 };
                let params = String::from_utf8_lossy(args).into_owned();
                let payload = rest.first().map_or(vec![], |p| p.to_vec());
                self.0.push(Event::Osc { len, params, payload });
            }
            [b"133", mark, ..] if matches!(mark.first(), Some(b'A' | b'D')) => self.0.push(Event::Gone),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], _ignore: bool, action: char) {
        let on = match (intermediates, action) {
            (b"?", 'h') => true,
            (b"?", 'l') => false,
            (b"?$", 'p') => {
                self.0.extend(params.iter().next().map(|p| Event::Query(p[0])).filter(|e| matches!(e, Event::Query(MODE..=MODE_TEXT_ACTIONS))));
                return;
            }
            (b"!", 'p') => {
                self.0.push(Event::Gone);
                return;
            }
            _ => return,
        };
        self.0.extend(params.iter().filter_map(|p| match p[0] {
            mode @ (MODE | MODE_ACTIONS | MODE_TEXT_ACTIONS) => Some(Event::Mode(mode, on)),
            47 | 1047 | 1049 => Some(Event::AltScreen(on)),
            2026 => Some(Event::Sync(on)),
            _ => None,
        }));
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if (intermediates, byte) == (b"", b'c') {
            self.0.push(Event::Gone);
        }
    }
}

/// Puts chunked messages back together (§3.3).
#[derive(Default)]
pub struct Assembler {
    partial: Option<Partial>,
}

struct Partial {
    kind: String,
    id: u32,
    /// The index the next chunk must have.
    next: u32,
    /// `f=1`: part of a full update.
    full: bool,
    /// When its last chunk arrived.
    last: Instant,
    payload: Vec<u8>,
}

impl Assembler {
    /// Whether a full update has started arriving but isn't all here.
    pub fn is_receiving_full_update(&self) -> bool {
        self.partial.as_ref().is_some_and(|p| p.full)
    }

    /// The message this sequence completes, if it does. Losing a chunk
    /// discards the message, and so what is still to come of it, since no
    /// later chunk has the index that's expected.
    pub fn push(&mut self, len: usize, params: &str, payload: &[u8], now: Instant) -> Option<Message> {
        let (mut kind, mut id, mut index, mut more, mut full) = (None, None, None, false, false);
        for (key, value) in params.split(':').filter_map(|p| p.split_once('=')) {
            match key {
                "t" => kind = Some(value),
                "i" => id = digits(value).filter(|i| *i < 1 << 31),
                "n" => index = digits(value),
                "m" => more = value == "1",
                "f" => full = value == "1",
                _ => {}
            }
        }
        let kind = kind.filter(|k| matches!(*k, "update" | "clear" | "announce"))?;
        let full = full && kind == "update";
        let continues = self.partial.take().filter(|p| id == Some(p.id) && index == Some(p.next) && p.kind == kind && p.full == full && now.duration_since(p.last) <= CHUNK_TIMEOUT);
        if len > CHUNK_BYTES {
            return None;
        }
        let payload = if more || index.is_some() {
            let (id, index) = (id?, index?);
            let mut message = match continues {
                Some(message) => message,
                None if index == 0 => Partial { kind: kind.into(), id, next: 0, full, last: now, payload: vec![] },
                None => return None,
            };
            message.payload.extend_from_slice(payload);
            if message.payload.len() > MESSAGE_BYTES.div_ceil(3) * 4 {
                return None;
            }
            if more {
                message.next += 1;
                message.last = now;
                self.partial = Some(message);
                return None;
            }
            message.payload
        } else {
            payload.to_vec()
        };
        if kind == "clear" {
            return Some(Message::Clear);
        }
        let json = decode(&payload).filter(|j| j.len() <= MESSAGE_BYTES)?;
        Some(if kind == "update" { Message::Update { json, full } } else { Message::Announce(json) })
    }
}

/// Which of our modes are set, readable while the terminal is parsing.
#[derive(Clone, Default)]
pub struct Modes(Arc<AtomicU8>);

impl Modes {
    pub fn set(&self, enabled: bool, accepts: Accepts) {
        let bits = [enabled, accepts.numeric, accepts.text];
        self.0.store(bits.iter().enumerate().map(|(i, on)| (*on as u8) << i).sum(), Ordering::Release);
    }

    /// The DECRPM reply to a query for one of our modes.
    pub fn report(&self, mode: u16) -> Option<String> {
        let bit = mode.checked_sub(MODE).filter(|b| *b < 3)?;
        let state = if self.0.load(Ordering::Acquire) >> bit & 1 == 1 { 1 } else { 2 };
        Some(format!("\x1b[?{mode};{state}$y"))
    }
}

/// Runs the session on a terminal's output.
#[derive(Default)]
pub struct Reader {
    scanner: Scanner,
    assembler: Assembler,
    modes: Modes,
    alt_screen: bool,
    /// Whether the session began on the alternate screen, and so ends
    /// with it.
    began_on_alt: bool,
    syncing: bool,
    /// Events waiting for a synchronised frame to be shown (§8.5).
    held: Vec<(Event, Instant)>,
    held_bytes: usize,
}

impl Reader {
    pub fn modes(&self) -> Modes {
        self.modes.clone()
    }

    /// Passes `bytes` to `draw`, acting on each sequence straight after
    /// the cells before it are drawn, so trees stay in step with frames
    /// and replies go out in the order they were asked for. `reply` gets
    /// the bytes to send back.
    pub fn read(&mut self, mut bytes: &[u8], session: &Mutex<Session>, now: Instant, mut draw: impl FnMut(&[u8]), mut reply: impl FnMut(Vec<u8>)) {
        while !bytes.is_empty() {
            let (n, events) = self.scanner.next(bytes);
            let (done, rest) = bytes.split_at(n);
            draw(done);
            bytes = rest;
            if events.is_empty() {
                continue;
            }
            let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
            for event in events {
                if let Event::Sync(on) = event {
                    self.syncing = on;
                } else {
                    if let Event::Osc { len, .. } = event {
                        self.held_bytes += len;
                    }
                    self.held.push((event, now));
                }
            }
            if !self.syncing || self.held_bytes > MAX_HELD_BYTES {
                self.held_bytes = 0;
                for (event, at) in std::mem::take(&mut self.held) {
                    self.handle(event, &mut session, at);
                }
            }
            self.modes.set(session.is_enabled(), session.accepts());
            for r in session.take_replies() {
                reply(r.to_bytes());
            }
        }
    }

    fn handle(&mut self, event: Event, session: &mut Session, now: Instant) {
        match event {
            Event::Mode(MODE, true) => {
                self.began_on_alt = self.alt_screen;
                self.assembler = Assembler::default();
                session.enable(now);
            }
            Event::Mode(MODE, false) | Event::Gone => session.end(),
            Event::Mode(MODE_ACTIONS, on) => session.set_accepts(Accepts { numeric: on, ..session.accepts() }),
            Event::Mode(_, on) => session.set_accepts(Accepts { text: on, ..session.accepts() }),
            Event::AltScreen(on) => {
                self.alt_screen = on;
                if !on && self.began_on_alt {
                    self.began_on_alt = false;
                    session.end();
                }
            }
            // Without the key it's text that was only printed, such as a
            // file or a log with a sequence in it. It's as if it wasn't
            // there, so it doesn't interrupt a message in chunks (§6.2).
            Event::Osc { params, .. } if !session.has_key(key(&params)) => {}
            Event::Osc { len, params, payload } => {
                if let Some(message) = self.assembler.push(len, &params, &payload, now) {
                    session.message(message, now);
                } else if self.assembler.is_receiving_full_update() {
                    session.arriving(now);
                }
            }
            // The terminal's own parser answers, with `Modes::report`.
            Event::Query(_) | Event::Sync(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Key;

    const FULL: &str = r#"{"full":true,"seq":1,"root":1,"focus":1,"name":"t","nodes":[{"id":1,"role":"group","label":"hello"}]}"#;

    struct Rig {
        reader: Reader,
        session: Mutex<Session>,
        drawn: Vec<u8>,
        replies: String,
        now: Instant,
    }

    impl Rig {
        fn new() -> Self {
            let session = Mutex::new(Session::default());
            session.lock().unwrap().fix_key(Key::new([12345, 54321, 33333]).unwrap());
            session.lock().unwrap().set_wanted(true, Instant::now());
            Self { reader: Reader::default(), session, drawn: vec![], replies: String::new(), now: Instant::now() }
        }

        fn read(&mut self, text: &str) -> &mut Self {
            let (drawn, replies) = (&mut self.drawn, &mut self.replies);
            self.reader.read(text.as_bytes(), &self.session, self.now, |b| drawn.extend(b), |r| replies.push_str(std::str::from_utf8(&r).unwrap()));
            self
        }

        fn has_tree(&self) -> bool {
            self.session.lock().unwrap().tree().is_some()
        }
    }

    fn osc(params: &str, payload: &str) -> String {
        without_key(&format!("{params}:k=12345.54321.33333"), payload)
    }

    fn without_key(params: &str, payload: &str) -> String {
        format!("\x1b]508;{params};{payload}\x1b\\")
    }

    fn full() -> String {
        osc("t=update:f=1", &encode(FULL.as_bytes()))
    }

    #[test]
    fn a_session_from_enable_to_disable() {
        let mut rig = Rig::new();
        rig.read(&full());
        assert!(!rig.has_tree());
        rig.read("\x1b[?2508h\x1b[?2509h");
        assert_eq!(rig.replies, "\x1b[?508;1;1;4;1024;10000;7;12345;54321;33333y\x1b[?508;2y");
        assert!(rig.read(&full()).has_tree());
        assert!(!rig.read("\x1b[?2508l").has_tree());
    }

    #[test]
    fn every_byte_is_drawn_however_it_is_split() {
        let text = format!("a\x1b[?2508hé{}\x1b[31mz", full());
        let mut rig = Rig::new();
        for b in text.as_bytes() {
            let drawn = &mut rig.drawn;
            rig.reader.read(&[*b], &rig.session, rig.now, |b| drawn.extend(b), |_| {});
        }
        assert_eq!(rig.drawn, text.as_bytes());
        assert!(rig.has_tree());
    }

    #[test]
    fn sequences_without_the_key_are_ignored() {
        let payload = encode(FULL.as_bytes());
        let mut rig = Rig::new();
        rig.read("\x1b[?2508h");
        for params in ["t=update:f=1", "t=update:f=1:k=1.1.1", "k=12345.54321.33333:t=update:f=1:k=1.1.1"] {
            assert!(!rig.read(&without_key(params, &payload)).has_tree(), "{params}");
        }
        // They don't interrupt a message in chunks, or ask for a new tree.
        let (a, b) = payload.split_at(32);
        rig.read(&osc("t=update:f=1:i=7:n=0:m=1", a)).read(&without_key("t=clear", "")).read(&without_key("t=update:f=1:i=7:n=1", "AAAA"));
        assert!(rig.read(&osc("t=update:f=1:i=7:n=1", b)).has_tree());
        rig.replies.clear();
        rig.read(&without_key("t=update", &encode(br#"{"seq":9}"#))).read(&without_key("t=clear", ""));
        assert!(rig.has_tree() && rig.replies.is_empty());
    }

    #[test]
    fn chunks_are_joined_before_decoding() {
        let payload = encode(FULL.as_bytes()).trim_end_matches('=').to_string();
        let (a, b) = payload.split_at(31);
        let mut rig = Rig::new();
        rig.read("\x1b[?2508h").read(&osc("t=update:f=1:i=7:n=0:m=1", a)).read("cells");
        assert!(!rig.has_tree());
        assert!(rig.read(&osc("t=update:f=1:i=7:n=1", b)).has_tree());
    }

    #[test]
    fn interrupted_late_and_oversized_chunks_are_discarded() {
        let payload = encode(FULL.as_bytes());
        let (a, b) = payload.split_at(32);
        let (first, last) = (osc("t=update:f=1:i=7:n=0:m=1", a), osc("t=update:f=1:i=7:n=1", b));
        let mut rig = Rig::new();
        rig.read("\x1b[?2508h").read(&first).read(&osc("t=announce:i=8", "e30=")).read(&last);
        assert!(!rig.has_tree());
        rig.read(&first);
        rig.now += Duration::from_millis(1100);
        assert!(!rig.read(&last).has_tree());

        // The limit is on each gap, not the whole message.
        let (b, c) = b.split_at(32);
        rig.read(&first);
        rig.now += Duration::from_millis(900);
        rig.read(&osc("t=update:f=1:i=7:n=1:m=1", b));
        rig.now += Duration::from_millis(900);
        assert!(rig.read(&osc("t=update:f=1:i=7:n=2", c)).has_tree());
        rig.read("\x1b[?2508l\x1b[?2508h");

        let padded = FULL.replace("hello", &"x".repeat(1000)).replace("\"seq\"", &format!("\"pad\":\"{}\",\"seq\"", "y".repeat(3000)));
        assert!(!rig.read(&osc("t=update:f=1", &encode(padded.as_bytes()))).has_tree());
    }

    #[test]
    fn messages_that_lost_a_chunk_are_discarded() {
        let payload = encode(FULL.as_bytes());
        let (a, rest) = payload.split_at(32);
        let (b, c) = rest.split_at(32);
        for chunks in [
            &[("n=0:m=1", a), ("n=2", c)][..],
            &[("n=1:m=1", b), ("n=2", c)],
            // On its own, the last chunk would do as a whole message.
            &[("n=2", &payload)],
            &[("n=0:m=1", a), ("n=0:m=1", a), ("n=2", c)],
            // There's no telling which chunk this is.
            &[("m=1", a), ("n=1", rest)],
        ] {
            let mut rig = Rig::new();
            rig.read("\x1b[?2508h");
            for (args, chunk) in chunks {
                rig.read(&osc(&format!("t=update:f=1:i=7:{args}"), chunk));
            }
            assert!(!rig.has_tree(), "{chunks:?}");
        }
    }

    #[test]
    fn the_full_flag_must_match_the_payload() {
        let mut rig = Rig::new();
        rig.read("\x1b[?2508h").read(&osc("t=update", &encode(FULL.as_bytes())));
        assert!(!rig.has_tree());
        rig.read(&full()).read(&osc("t=update:f=1", &encode(br#"{"seq":2}"#)));
        assert_eq!(rig.session.lock().unwrap().tree().unwrap().seq, 1);
    }

    #[test]
    fn only_a_full_update_arriving_holds_off_the_retry() {
        let retried = |params: &str| {
            let mut rig = Rig::new();
            rig.read("\x1b[?2508h");
            rig.now += Duration::from_millis(1900);
            rig.read(&osc(params, "AAAA"));
            let mut session = rig.session.lock().unwrap();
            // The rest never comes, so it's asked for again in the end.
            [2500, 4000].map(|ms| {
                session.poll(rig.now + Duration::from_millis(ms - 1900));
                !session.take_replies().is_empty()
            })
        };
        assert_eq!(retried("t=update:f=1:i=1:n=0:m=1"), [false, true]);
        assert_eq!(retried("t=update:i=1:n=0:m=1"), [true, false]);
    }

    #[test]
    fn the_chunk_limit_counts_the_whole_sequence() {
        let sized = |len: usize| {
            let mut scanner = Scanner::default();
            let text = osc("t=update", &"A".repeat(len - osc("t=update", "").len()));
            assert_eq!(text.len(), len);
            match &scanner.next(text.as_bytes()).1[..] {
                [Event::Osc { len, .. }] => *len,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!((sized(4096), sized(4097)), (4096, 4097));
    }

    #[test]
    fn sessions_end_when_the_program_is_clearly_gone() {
        for end in ["\x1bc", "\x1b[!p", "\x1b[?1049l", "\x1b]133;A\x07", "\x1b]133;D;0\x1b\\"] {
            let mut rig = Rig::new();
            rig.read("\x1b[?1049h\x1b[?2508h").read(&full());
            assert!(rig.has_tree());
            assert!(!rig.read(end).has_tree(), "{end:?}");
        }
        // Begun on the main screen, so it outlives a trip to the other one.
        let mut rig = Rig::new();
        rig.read("\x1b[?2508h").read(&full());
        assert!(rig.read("\x1b[?1049h\x1b[?1049l").has_tree());
    }

    #[test]
    fn trees_wait_for_synchronised_frames() {
        let mut rig = Rig::new();
        rig.read("\x1b[?2508h\x1b[?2026h").read(&full());
        assert!(!rig.has_tree());
        assert!(rig.read("\x1b[?2026l").has_tree());
    }

    #[test]
    fn modes_are_reported() {
        let mut rig = Rig::new();
        let modes = rig.reader.modes();
        assert_eq!(modes.report(2508).unwrap(), "\x1b[?2508;2$y");
        // The action modes only count after 2508.
        rig.read("\x1b[?2510h\x1b[?2508h");
        assert_eq!(modes.report(2510).unwrap(), "\x1b[?2510;2$y");
        rig.read("\x1b[?2510h");
        assert_eq!(modes.report(2508).unwrap(), "\x1b[?2508;1$y");
        assert_eq!(modes.report(2509).unwrap(), "\x1b[?2509;2$y");
        assert_eq!(modes.report(2510).unwrap(), "\x1b[?2510;1$y");
        assert_eq!(modes.report(2026), None);
    }
}
