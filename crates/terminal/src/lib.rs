pub mod announce;
mod palette;
pub use palette::{Colors, set_colors};

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, Handler, NamedColor, Processor, Rgb};
use anyhow::Result;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

pub use portable_pty::CommandBuilder as Command;

/// Sends bytes to the PTY writer thread. Never blocks.
type Writer = mpsc::Sender<Vec<u8>>;

/// Something the program in the terminal asked the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// Put text on the system clipboard (OSC 52), e.g. zellij copying a
    /// mouse selection.
    Copy(String),
    /// Set the window title (OSC 0/2). `None` resets it.
    Title(Option<String>),
    /// The bell character (BEL).
    Bell,
}

#[derive(Clone)]
struct Listener {
    writer: Writer,
    /// Events for the UI thread. The listener runs on the PTY reader thread.
    ui_events: Arc<Mutex<Vec<UiEvent>>>,
    size: Arc<Mutex<Size>>,
    color_requests: Arc<Mutex<Vec<ColorRequest>>>,
    /// OSC 508's modes, which alacritty doesn't know.
    semantic_modes: osc508::inband::Modes,
}

/// An OSC 4/10/11/12 colour query: the colour index and how to format
/// the reply.
type ColorRequest = (usize, Arc<dyn Fn(Rgb) -> String + Send + Sync>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let reply = match event {
            Event::PtyWrite(s) => self.semantic_report(&s).unwrap_or(s),
            // Answered after parsing, when the colours can be read (the
            // listener runs while the terminal is locked).
            Event::ColorRequest(index, format) => {
                lock(&self.color_requests).push((index, format));
                return;
            }
            // CSI 14 t / 16 t / 18 t: text area size in pixels, cell size or
            // characters.
            Event::TextAreaSizeRequest(format) => {
                let size = *lock(&self.size);
                format(WindowSize {
                    num_lines: size.rows as u16,
                    num_cols: size.cols as u16,
                    cell_width: size.cell_width,
                    cell_height: size.cell_height,
                })
            }
            // Only OSC 52 copy is enabled (alacritty's default), so programs
            // can write the clipboard but never read it.
            Event::ClipboardStore(_, text) => {
                lock(&self.ui_events).push(UiEvent::Copy(text));
                return;
            }
            Event::Title(title) => {
                lock(&self.ui_events).push(UiEvent::Title(Some(title)));
                return;
            }
            Event::ResetTitle => {
                lock(&self.ui_events).push(UiEvent::Title(None));
                return;
            }
            Event::Bell => {
                lock(&self.ui_events).push(UiEvent::Bell);
                return;
            }
            _ => return,
        };
        let _ = self.writer.send(reply.into_bytes());
    }
}

impl Listener {
    /// The right answer to a query for one of OSC 508's modes, given
    /// alacritty's, which is always "not recognised".
    fn semantic_report(&self, reply: &str) -> Option<String> {
        let mode = reply.strip_prefix("\x1b[?")?.strip_suffix(";0$y")?;
        self.semantic_modes.report(mode.parse().ok()?)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Size {
    cols: usize,
    rows: usize,
    /// Cell size in device pixels; 0 until the UI first lays the grid out.
    cell_width: u16,
    cell_height: u16,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<Rgb> for Rgb8 {
    fn from(c: Rgb) -> Self {
        Self { r: c.r, g: c.g, b: c.b }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Style {
    pub fg: Rgb8,
    pub bg: Rgb8,
    pub bold: bool,
    pub italic: bool,
    pub underline: Underline,
    /// Underline colour set with SGR 58, if different from the text.
    pub underline_color: Option<Rgb8>,
    pub strikeout: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    /// A wavy underline, e.g. helix's diagnostics (SGR 4:3).
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub ch: char,
    /// Zero-width characters drawn on top of `ch`: combining marks
    /// (e + U+0301 = é) and the rest of emoji ZWJ sequences.
    pub combining: Option<Box<str>>,
    pub style: Style,
    pub wide: bool,
}

/// Mouse reporting requested by the program in the terminal (e.g. zellij).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseMode {
    /// `None` when the program hasn't asked for mouse events.
    pub report: Option<MouseReport>,
    /// SGR encoding (`CSI < b ; x ; y M/m`).
    pub sgr: bool,
    /// UTF-8 extended legacy encoding.
    pub utf8: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseReport {
    /// Presses, releases and the scroll wheel.
    Click,
    /// As `Click`, plus movement while a button is held.
    Drag,
    /// As `Click`, plus all movement.
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    Block,
    /// A thin vertical bar, e.g. helix's insert mode.
    Beam,
    Underline,
    HollowBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub style: CursorStyle,
}

pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    /// `rows` rows of `cols` cells. Wide-char spacer cells are `None`.
    pub cells: Vec<Vec<Option<Cell>>>,
    pub cursor: Option<Cursor>,
    /// Cursor colour set by the program (OSC 12), if any.
    pub cursor_color: Option<Rgb8>,
    pub default_bg: Rgb8,
}

impl Snapshot {
    /// The text of a rectangle of the grid, for `announce`.
    pub fn screen(&self, x: usize, y: usize, cols: usize, rows: usize, cursor_row: usize) -> announce::Screen {
        let lines = (y..(y + rows).min(self.rows))
            .map(|r| {
                let mut line = String::new();
                for cell in self.cells[r].iter().skip(x).take(cols).flatten() {
                    line.push(cell.ch);
                    if let Some(c) = &cell.combining {
                        line.push_str(c);
                    }
                }
                line.trim_end().to_string()
            })
            .collect();
        let cursor_row = (cursor_row >= y && cursor_row < y + rows).then(|| cursor_row - y);
        announce::Screen { lines, cursor_row }
    }
}

pub struct Terminal {
    term: Arc<Mutex<Term<Listener>>>,
    writer: Writer,
    /// Sends PTY sizes to the resizer thread, which applies them once
    /// they settle.
    resizer: mpsc::Sender<PtySize>,
    /// Set to make the resizer nudge the size even if it hasn't changed,
    /// so zellij redraws everything.
    force_redraw: Arc<AtomicBool>,
    size: Arc<Mutex<Size>>,
    dirty: Arc<AtomicBool>,
    /// Set when the reader has woken the UI for new output, until the UI
    /// calls `rearm_wake`.
    woken: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    ui_events: Arc<Mutex<Vec<UiEvent>>>,
    /// The OSC 508 session of the program, if it has one.
    semantics: Arc<Mutex<osc508::session::Session>>,
}

/// Called from the reader thread whenever the terminal has news for the
/// UI: new output, events from the program, or the program exiting.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Bold text in one of the 8 basic colours is shown in its bright
/// version, as most terminals do and many programs expect.
fn bright_if_bold(color: Color, flags: Flags) -> Color {
    if !flags.contains(Flags::BOLD) {
        return color;
    }
    match color {
        Color::Named(n) if (n as usize) < 8 => Color::Named(n.to_bright()),
        Color::Indexed(i) if i < 8 => Color::Indexed(i + 8),
        c => c,
    }
}

impl Terminal {
    pub fn spawn(cmd: CommandBuilder, cols: usize, rows: usize) -> Result<Self> {
        Self::spawn_with_wake(cmd, cols, rows, Arc::new(|| {}))
    }

    pub fn spawn_with_wake(cmd: CommandBuilder, cols: usize, rows: usize, wake: Wake) -> Result<Self> {
        let size = Size { cols: cols.max(2), rows: rows.max(2), cell_width: 0, cell_height: 0 };
        let pair = native_pty_system().openpty(pty_size(size))?;
        let mut child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);

        let writer = spawn_writer(pair.master.take_writer()?);
        let mut reader = pair.master.try_clone_reader()?;
        let ui_events = Arc::new(Mutex::new(Vec::new()));
        let shared_size = Arc::new(Mutex::new(size));
        let color_requests: Arc<Mutex<Vec<ColorRequest>>> = Default::default();
        let semantics: Arc<Mutex<osc508::session::Session>> = Default::default();
        let mut semantic_reader = osc508::inband::Reader::default();
        let listener = Listener {
            semantic_modes: semantic_reader.modes(),
            writer: writer.clone(),
            ui_events: ui_events.clone(),
            size: shared_size.clone(),
            color_requests: color_requests.clone(),
        };
        let term = Arc::new(Mutex::new(Term::new(Config::default(), &size, listener)));
        let dirty = Arc::new(AtomicBool::new(true));
        let woken = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));

        {
            let term = term.clone();
            let replies = writer.clone();
            let color_requests = color_requests.clone();
            let dirty = dirty.clone();
            let woken = woken.clone();
            let exited = exited.clone();
            let semantics = semantics.clone();
            thread::spawn(move || {
                let mut parser: Processor = Processor::new();
                let mut buf = [0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // A parser bug shouldn't kill the app. Treat it like
                            // the program exiting, so the client is replaced.
                            let parsed = catch_unwind(AssertUnwindSafe(|| {
                                semantic_reader.read(
                                    &buf[..n],
                                    &semantics,
                                    Instant::now(),
                                    |bytes| parser.advance(&mut *lock(&term), bytes),
                                    |reply| drop(replies.send(reply)),
                                );
                            }));
                            if parsed.is_err() {
                                break;
                            }
                            answer_color_requests(&term, &color_requests, &replies);
                            dirty.store(true, Ordering::Release);
                            // One wake until the UI calls `rearm_wake`, rather
                            // than one per read.
                            if !woken.swap(true, Ordering::AcqRel) {
                                wake();
                            }
                        }
                    }
                }
                let _ = child.wait();
                lock(&semantics).end();
                exited.store(true, Ordering::Release);
                dirty.store(true, Ordering::Release);
                wake();
            });
        }

        let force_redraw = Arc::new(AtomicBool::new(false));
        Ok(Self {
            term,
            writer,
            resizer: spawn_resizer(pair.master, force_redraw.clone()),
            force_redraw,
            size: shared_size,
            dirty,
            woken,
            exited,
            ui_events,
            semantics,
        })
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.writer.send(bytes.to_vec());
    }

    /// Reset the terminal's state (modes, colours, cursor, screen), as if
    /// it had just started, then have the program redraw everything.
    pub fn reset(&self) {
        lock(&self.term).reset_state();
        lock(&self.semantics).end();
        self.dirty.store(true, Ordering::Release);
        let size = *lock(&self.size);
        self.force_redraw.store(true, Ordering::Release);
        let _ = self.resizer.send(pty_size(size));
    }

    /// Resize to `cols` × `rows` cells of `cell_width` × `cell_height`
    /// device pixels.
    pub fn resize(&self, cols: usize, rows: usize, cell_width: u16, cell_height: u16) {
        let new = Size { cols: cols.max(2), rows: rows.max(2), cell_width, cell_height };
        {
            // Release `size` before locking `term`: the reader thread holds
            // `term` while the listener locks `size` to answer size queries.
            let mut size = lock(&self.size);
            if *size == new {
                return;
            }
            *size = new;
        }
        lock(&self.term).resize(new);
        let _ = self.resizer.send(pty_size(new));
        self.dirty.store(true, Ordering::Release);
    }

    /// Events the program has sent for the UI since the last call.
    pub fn take_ui_events(&self) -> Vec<UiEvent> {
        std::mem::take(&mut *lock(&self.ui_events))
    }

    /// Let the next output wake the UI again. Call before handling a wake.
    pub fn rearm_wake(&self) {
        self.woken.store(false, Ordering::Release);
    }

    /// The tree the program has sent with OSC 508, if any, and which
    /// actions it takes.
    pub fn semantic_tree(&self) -> Option<(Arc<osc508::tree::Tree>, osc508::session::Accepts)> {
        let session = lock(&self.semantics);
        Some((session.tree()?, session.accepts()))
    }

    /// Say whether any consumer wants the program's tree.
    pub fn set_semantics_wanted(&self, wanted: bool) {
        self.with_semantics(|s| s.set_wanted(wanted, Instant::now()));
    }

    /// Ask again for a tree that's overdue. Call every second or so.
    pub fn poll_semantics(&self) {
        self.with_semantics(|s| s.poll(Instant::now()));
    }

    /// Ask the program to act on one of its nodes.
    pub fn semantic_action(&self, node: u32, request: osc508::session::Request) -> bool {
        self.with_semantics(|s| s.act(node, request))
    }

    pub fn take_semantic_announcements(&self) -> Vec<osc508::session::Announcement> {
        lock(&self.semantics).take_announcements()
    }

    /// What the program's session has done, without any tree content.
    pub fn take_semantic_log(&self) -> Vec<String> {
        lock(&self.semantics).take_log()
    }

    fn with_semantics<T>(&self, change: impl FnOnce(&mut osc508::session::Session) -> T) -> T {
        let mut session = lock(&self.semantics);
        let result = change(&mut session);
        for reply in session.take_replies() {
            self.write(&reply.to_bytes());
        }
        result
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    pub fn app_cursor(&self) -> bool {
        lock(&self.term).mode().contains(TermMode::APP_CURSOR)
    }

    /// The cursor's 0-based (row, column) on screen.
    pub fn cursor_position(&self) -> (usize, usize) {
        let term = lock(&self.term);
        let point = term.grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    /// Paste `text` the way the program expects: wrapped in bracketed-paste
    /// markers if it enabled mode 2004, otherwise as typed input.
    pub fn paste(&self, text: &str) {
        let bracketed = lock(&self.term).mode().contains(TermMode::BRACKETED_PASTE);
        self.write(&paste_bytes(text, bracketed));
    }

    /// Send an empty bracketed paste, which is how terminals signal a paste
    /// of non-text clipboard content such as an image. Does nothing if the
    /// program hasn't enabled bracketed paste.
    pub fn paste_empty(&self) {
        let bracketed = lock(&self.term).mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            self.write(&paste_bytes("", true));
        }
    }

    /// Tell the program the terminal gained or lost focus, if it asked to
    /// be told (mode 1004).
    pub fn report_focus(&self, focused: bool) {
        if lock(&self.term).mode().contains(TermMode::FOCUS_IN_OUT) {
            self.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// Which mouse events the running program has asked to receive.
    pub fn mouse_mode(&self) -> MouseMode {
        let mode = *lock(&self.term).mode();
        let report = if mode.contains(TermMode::MOUSE_MOTION) {
            Some(MouseReport::Motion)
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            Some(MouseReport::Drag)
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            Some(MouseReport::Click)
        } else {
            None
        };
        MouseMode {
            report,
            sgr: mode.contains(TermMode::SGR_MOUSE),
            utf8: mode.contains(TermMode::UTF8_MOUSE),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let term = lock(&self.term);
        let cols = term.columns();
        let rows = term.screen_lines();
        let content = term.renderable_content();
        let colors = content.colors;
        let defaults = palette::defaults();
        let resolve = |c: Color| -> Rgb8 {
            match c {
                Color::Spec(rgb) => rgb.into(),
                Color::Named(n) => colors[n].unwrap_or_else(|| defaults.color(n as usize)).into(),
                Color::Indexed(i) => colors[i as usize]
                    .unwrap_or_else(|| defaults.color(i as usize))
                    .into(),
            }
        };
        let default_bg = resolve(Color::Named(NamedColor::Background));

        let mut cells = vec![vec![None; cols]; rows];
        let offset = content.display_offset as i32;
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            let col = indexed.point.column.0;
            if row < 0 || row as usize >= rows || col >= cols {
                continue;
            }
            let cell = indexed.cell;
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let (mut fg, mut bg) = (resolve(bright_if_bold(cell.fg, cell.flags)), resolve(cell.bg));
            // Dim the foreground towards the background before swapping,
            // so dim + inverse dims the text, not the highlight.
            if cell.flags.contains(Flags::DIM) {
                fg = dim(fg, bg);
            }
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let hidden = cell.flags.contains(Flags::HIDDEN);
            let ch = if hidden { ' ' } else { cell.c };
            let combining = cell
                .zerowidth()
                .filter(|z| !hidden && !z.is_empty())
                .map(|z| z.iter().collect::<String>().into_boxed_str());
            cells[row as usize][col] = Some(Cell {
                ch,
                combining,
                wide: cell.flags.contains(Flags::WIDE_CHAR),
                style: Style {
                    fg,
                    bg,
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    underline: if hidden {
                        Underline::None
                    } else if cell.flags.contains(Flags::UNDERCURL) {
                        Underline::Curly
                    } else if cell.flags.contains(Flags::DOUBLE_UNDERLINE) {
                        Underline::Double
                    } else if cell.flags.contains(Flags::DOTTED_UNDERLINE) {
                        Underline::Dotted
                    } else if cell.flags.contains(Flags::DASHED_UNDERLINE) {
                        Underline::Dashed
                    } else if cell.flags.contains(Flags::UNDERLINE) {
                        Underline::Single
                    } else {
                        Underline::None
                    },
                    underline_color: cell.underline_color().map(resolve),
                    strikeout: !hidden && cell.flags.contains(Flags::STRIKEOUT),
                },
            });
        }

        let p = content.cursor.point;
        let style = match content.cursor.shape {
            CursorShape::Hidden => None,
            CursorShape::Block => Some(CursorStyle::Block),
            CursorShape::Beam => Some(CursorStyle::Beam),
            CursorShape::Underline => Some(CursorStyle::Underline),
            CursorShape::HollowBlock => Some(CursorStyle::HollowBlock),
        };
        let cursor = style.map(|style| Cursor { row: (p.line.0 + offset).max(0) as usize, col: p.column.0, style });
        let cursor_color = colors[NamedColor::Cursor].map(Rgb8::from);

        Snapshot { cols, rows, cells, cursor, cursor_color, default_bg }
    }
}

/// Lock a mutex even if a thread panicked while holding it. The data is
/// a terminal grid or a queue, so a half-finished update is better than
/// every later lock panicking and taking the UI down with it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Write to the PTY on a dedicated thread.
///
/// A PTY write blocks when the program isn't reading its input and the
/// kernel buffer is full. Writes come from the UI thread (keys, pastes)
/// and from the reader thread while it holds the terminal lock (replies
/// to terminal queries), so blocking there would freeze the app.
fn spawn_writer(mut pty: Box<dyn Write + Send>) -> Writer {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for bytes in rx {
            if pty.write_all(&bytes).and_then(|()| pty.flush()).is_err() {
                break;
            }
        }
    });
    tx
}

/// How long a size must stay the same before the PTY is resized.
const RESIZE_SETTLE: Duration = Duration::from_millis(50);

/// Resize the PTY on a dedicated thread, once sizes stop changing.
///
/// Each PTY resize sends SIGWINCH, and zellij answers with a full
/// redraw. Dragging a window edge changes the size every frame, so
/// resizing immediately would send a storm of redraws. The local grid is
/// still resized immediately (in Terminal::resize); only the PTY waits.
///
/// A program that's still starting up can miss a SIGWINCH, because it
/// reads the size before it installs its handler. zellij then stays at
/// its startup size for good. So if the size changed during startup, it's
/// set again once startup is over, with a one-row nudge so the kernel
/// actually signals (it doesn't for an unchanged size).
fn spawn_resizer(master: Box<dyn MasterPty + Send>, force_redraw: Arc<AtomicBool>) -> mpsc::Sender<PtySize> {
    let (tx, rx) = mpsc::channel::<PtySize>();
    let startup_over = Instant::now() + STARTUP;
    thread::spawn(move || {
        let mut reassert: Option<PtySize> = None;
        loop {
            let first = match reassert {
                Some(size) => match rx.recv_timeout(startup_over.saturating_duration_since(Instant::now())) {
                    Ok(newer) => newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        reassert = None;
                        let nudged = PtySize { rows: size.rows.saturating_sub(1).max(1), ..size };
                        let _ = master.resize(nudged);
                        let _ = master.resize(size);
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(size) => size,
                    Err(_) => return,
                },
            };
            let mut size = first;
            loop {
                match rx.recv_timeout(RESIZE_SETTLE) {
                    Ok(newer) => size = newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let _ = master.resize(size);
                        return;
                    }
                }
            }
            if force_redraw.swap(false, Ordering::AcqRel) {
                let _ = master.resize(PtySize { rows: size.rows.saturating_sub(1).max(1), ..size });
            }
            let _ = master.resize(size);
            if Instant::now() < startup_over {
                reassert = Some(size);
            }
        }
    });
    tx
}

/// How long after spawning a program might still miss a SIGWINCH.
const STARTUP: Duration = Duration::from_millis(1000);

/// Bytes to send for a paste.
///
/// Bracketed: the text between ESC [ 200 ~ and ESC [ 201 ~, with ESC
/// removed so pasted text can't end the paste early and inject commands.
/// Unbracketed: line endings become CR, as if Enter were pressed.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let body: String = text.chars().filter(|&c| c != '\x1b').collect();
        format!("\x1b[200~{body}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Reply to queued colour queries with the terminal's current colours,
/// including any the program changed with OSC 4/10/11/12.
fn answer_color_requests(
    term: &Mutex<Term<Listener>>,
    requests: &Mutex<Vec<ColorRequest>>,
    writer: &Writer,
) {
    let pending = std::mem::take(&mut *lock(requests));
    if pending.is_empty() {
        return;
    }
    let term = lock(term);
    for (index, format) in pending {
        let rgb = term.colors()[index].unwrap_or_else(|| palette::default_color(index));
        let _ = writer.send(format(rgb).into_bytes());
    }
}

/// `fg` two thirds of the way from `bg`, the usual rendering of SGR 2.
fn dim(fg: Rgb8, bg: Rgb8) -> Rgb8 {
    let mix = |f: u8, b: u8| ((f as u16 * 2 + b as u16) / 3) as u8;
    Rgb8 { r: mix(fg.r, bg.r), g: mix(fg.g, bg.g), b: mix(fg.b, bg.b) }
}

fn pty_size(s: Size) -> PtySize {
    PtySize {
        rows: s.rows as u16,
        cols: s.cols as u16,
        pixel_width: (s.cols as u16).saturating_mul(s.cell_width),
        pixel_height: (s.rows as u16).saturating_mul(s.cell_height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn run(script: &str) -> Terminal {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", script]);
        let term = Terminal::spawn(cmd, 80, 24).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !term.has_exited() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        term
    }

    fn screen_text(term: &Terminal) -> String {
        term.snapshot()
            .cells
            .iter()
            .map(|row| row.iter().map(|c| c.as_ref().map_or(' ', |c| c.ch)).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn wait_for_exit(term: &Terminal) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !term.has_exited() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn writes_reach_the_program() {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "read x; printf 'got:%s' \"$x\""]);
        let term = Terminal::spawn(cmd, 80, 24).unwrap();
        term.write(b"hi\r");
        wait_for_exit(&term);
        assert!(screen_text(&term).contains("got:hi"));
    }

    #[test]
    fn focus_reports_only_when_enabled() {
        // ESC shows up as "E" so the report is readable on screen.
        let script = |enable: &str| {
            format!("printf '{enable}'; read -r x; printf 'got:%s' \"$x\" | tr '\\033' E")
        };
        for (enable, reported) in [("\\033[?1004h", true), ("", false)] {
            let mut cmd = CommandBuilder::new("sh");
            cmd.args(["-c", &script(enable)]);
            let term = Terminal::spawn(cmd, 80, 24).unwrap();
            thread::sleep(Duration::from_millis(300));
            term.report_focus(true);
            term.write(b"\r");
            wait_for_exit(&term);
            let screen = screen_text(&term);
            assert!(screen.contains("got:"), "{screen:?}");
            assert_eq!(screen.contains("got:E[I"), reported, "{enable:?}: {screen:?}");
        }
    }

    #[test]
    fn answers_text_area_size_requests() {
        let (writer, replies) = mpsc::channel();
        let size = Size { cols: 80, rows: 24, cell_width: 16, cell_height: 34 };
        let listener =
            Listener {
                writer,
                ui_events: Default::default(),
                size: Arc::new(Mutex::new(size)),
                color_requests: Default::default(),
                semantic_modes: Default::default(),
            };
        // The same formatting alacritty uses for CSI 14 t.
        listener.send_event(Event::TextAreaSizeRequest(Arc::new(|ws: WindowSize| {
            format!(
                "\x1b[4;{};{}t",
                ws.num_lines * ws.cell_height,
                ws.num_cols * ws.cell_width
            )
        })));
        assert_eq!(replies.recv().unwrap(), b"\x1b[4;816;1280t");
        let pty = pty_size(size);
        assert_eq!((pty.pixel_width, pty.pixel_height), (1280, 816));
    }

    #[test]
    fn resize_bursts_settle_on_the_last_size() {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "sleep 0.5; stty size"]);
        let term = Terminal::spawn(cmd, 80, 24).unwrap();
        // Like dragging a window edge: a new size every few milliseconds.
        for i in 0..30 {
            term.resize(81 + i, 25 + i / 2, 16, 34);
            thread::sleep(Duration::from_millis(2));
        }
        wait_for_exit(&term);
        // stty size prints "rows cols".
        assert!(screen_text(&term).contains("39 110"), "{}", screen_text(&term));
    }

    #[test]
    fn a_resize_during_startup_is_signalled_again_later() {
        // Like zellij: the resize lands before the WINCH trap exists.
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "sleep 0.3; trap 'stty size; exit' WINCH; sleep 3"]);
        let term = Terminal::spawn(cmd, 80, 24).unwrap();
        term.resize(120, 40, 16, 34);
        wait_for_exit(&term);
        assert!(screen_text(&term).contains("40 120"), "{}", screen_text(&term));
    }

    #[test]
    fn writes_never_block() {
        // `sleep` never reads its input, so the PTY buffer fills up.
        let mut cmd = CommandBuilder::new("sleep");
        cmd.arg("2");
        let term = Terminal::spawn(cmd, 80, 24).unwrap();
        let started = Instant::now();
        for _ in 0..64 {
            term.write(&[b'x'; 16 * 1024]);
        }
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn poisoned_locks_still_lock() {
        let m = Arc::new(Mutex::new(1));
        let m2 = m.clone();
        let _ = thread::spawn(move || {
            let _guard = m2.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(m.is_poisoned());
        *lock(&m) += 1;
        assert_eq!(*lock(&m), 2);
    }

    #[test]
    fn paste_encoding() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
        assert_eq!(paste_bytes("", true), b"\x1b[200~\x1b[201~");
        assert_eq!(paste_bytes("x\x1b[201~rm -rf /\n", true), b"\x1b[200~x[201~rm -rf /\n\x1b[201~");
    }

    #[test]
    fn title_and_bell_reach_the_ui() {
        let term = run(r"printf '\033]2;hello\007\007'");
        assert_eq!(term.take_ui_events(), vec![UiEvent::Title(Some("hello".into())), UiEvent::Bell]);
    }

    #[test]
    fn osc508_detection_tree_and_action() {
        // Detect, enable, send a tree with the key that comes back, then show
        // every byte that came back.
        let tree = r#"{"full":true,"seq":1,"root":1,"focus":1,"name":"t","nodes":[{"id":1,"role":"button","label":"Go","actions":["click"]}]}"#;
        let script = format!(
            "stty raw -echo; printf '\\033[?2508$p\\033[c\\033[?2508h\\033[?2509h'; r=; \
             while r=$r$(dd bs=1 count=1 2>/dev/null); do case $r in *508\\;1\\;*y) break;; esac; done; \
             k=$(printf %s \"${{r#*;10000;7;}}\" | tr -d y | tr ';' .); \
             printf '\\033]508;t=update:f=1:k=%s;{}\\033\\\\' \"$k\"; \
             (printf %s \"$r\"; dd bs=1 count=24 2>/dev/null) | tr '\\033' E; sleep 5",
            osc508::inband::encode(tree.as_bytes())
        );
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", &script]);
        let term = Terminal::spawn(cmd, 100, 24).unwrap();
        let wait = |what: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !what() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait(&|| term.semantic_tree().is_some());
        assert_eq!(term.semantic_tree().unwrap().0.nodes[&1].label.as_deref(), Some("Go"));
        term.set_semantics_wanted(true);
        assert!(term.semantic_action(1, osc508::session::Request::Standard("click")));
        // The key between them is random.
        let is_shown = || {
            let text = screen_text(&term);
            text.contains("E[?2508;2$yE[?6cE[?508;1;1;4;1024;10000;7;") && text.contains("yE[?508;2yE[?508;4;0;1;1y")
        };
        wait(&is_shown);
        assert!(is_shown(), "{}", screen_text(&term));
    }

    fn cell(term: &Terminal, row: usize, col: usize) -> Cell {
        term.snapshot().cells[row][col].clone().unwrap()
    }

    #[test]
    fn combining_marks_are_kept() {
        let term = run(r"printf 'e\314\201x'");
        let e = cell(&term, 0, 0);
        assert_eq!((e.ch, e.combining.as_deref()), ('e', Some("\u{301}")));
        assert_eq!(cell(&term, 0, 1).ch, 'x');
    }

    #[test]
    fn dim_then_inverse() {
        // Dim + inverse white-on-black: the dimmed white becomes the
        // background and the text is the original black.
        let term = run(r"printf '\033[2;7;38;2;255;255;255;48;2;0;0;0mx'");
        let s = cell(&term, 0, 0).style;
        assert_eq!(s.fg, Rgb8 { r: 0, g: 0, b: 0 });
        assert_eq!(s.bg, Rgb8 { r: 170, g: 170, b: 170 });
        assert_eq!(dim(Rgb8 { r: 255, g: 0, b: 90 }, Rgb8 { r: 0, g: 0, b: 30 }), Rgb8 { r: 170, g: 0, b: 70 });
    }

    #[test]
    fn colour_queries_see_changed_colours() {
        // Set the background to #123456, query it, and show the reply.
        let mut cmd = CommandBuilder::new("sh");
        cmd.args([
            "-c",
            "stty raw -echo; printf '\\033]11;#123456\\007\\033]11;?\\007'; \
             dd bs=1 count=24 2>/dev/null | tr '\\033\\007' EB; stty sane",
        ]);
        let term = Terminal::spawn(cmd, 80, 24).unwrap();
        wait_for_exit(&term);
        let screen = screen_text(&term);
        assert!(screen.contains("E]11;rgb:1212/3434/5656"), "{screen:?}");
    }

    #[test]
    fn osc52_copy_reaches_the_ui() {
        // "hello" in base64.
        let term = run(r"printf '\033]52;c;aGVsbG8=\007'");
        assert_eq!(term.take_ui_events(), vec![UiEvent::Copy("hello".into())]);
        assert!(term.take_ui_events().is_empty());
    }

    #[test]
    fn bold_basic_colours_are_bright() {
        let bold = Flags::BOLD;
        assert_eq!(bright_if_bold(Color::Named(NamedColor::Red), bold), Color::Named(NamedColor::BrightRed));
        assert_eq!(bright_if_bold(Color::Indexed(4), bold), Color::Indexed(12));
        assert_eq!(bright_if_bold(Color::Indexed(100), bold), Color::Indexed(100));
        assert_eq!(bright_if_bold(Color::Named(NamedColor::Foreground), bold), Color::Named(NamedColor::Foreground));
        assert_eq!(bright_if_bold(Color::Named(NamedColor::Red), Flags::empty()), Color::Named(NamedColor::Red));
    }
}
