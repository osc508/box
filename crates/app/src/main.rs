mod about;
mod action;
mod announce;
mod box_drawing;
mod commands;
mod config;
mod context_menu;
mod debug_view;
mod dock;
mod notify;
mod env;
mod fonts;
mod find;
mod keys;
mod links;
mod mouse;
mod palette;
mod semantic;
mod terminal_view;
mod theme;
mod window_state;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;

use gpui::{
    App, Bounds, ClipboardItem, ElementInputHandler, EntityInputHandler, UTF16Selection, Context, KeyBinding, Menu, MenuItem, SystemMenuType, actions, FocusHandle, Focusable, KeyDownEvent, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent, SharedString,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, point, prelude::*, px, rgb, size, linear_gradient, linear_color_stop, Rgba,
    AccessibleAction, Role, Toggled,
};
use commands::CommandId;
use action::Action;
use context_menu::ContextMenu;
use palette::{Palette, RenameTarget};
use terminal::{Command, Terminal, UiEvent};
use zellij::Session;

actions!(
    app,
    [
        About,
        Quit,
        Hide,
        HideOthers,
        ShowAll,
        Minimize,
        Zoom,
        Paste,
        ClearScreen,
        OpenCommandPalette,
        OpenSettings,
        IncreaseFontSize,
        DecreaseFontSize,
        ResetFontSize
    ]
);

/// Nerd Font icons (MIT licensed, see assets/fonts), used as a fallback
/// for the terminal font.
const SYMBOLS_FONT: &[u8] = include_bytes!("../assets/fonts/SymbolsNerdFontMono-Regular.ttf");

const SIDEBAR_WIDTH: f32 = 240.0;
const SIDEBAR_SLIDE: Duration = Duration::from_millis(100);
/// How long pane boxes take to slide into place after a pane is created
/// or closed.
const PANE_SLIDE: Duration = Duration::from_millis(100);
const SIDEBAR_MIN_WIDTH: f32 = 160.0;
const SIDEBAR_MAX_WIDTH: f32 = 480.0;
/// Horizontal padding inside tab rows. Session rows use it as their left
/// padding so session names line up with the tab icons below them.
const TAB_PADDING_X: f32 = 10.0;
/// The line the traffic lights, the sidebar toggle, the sidebar header and
/// the top pane titles are all centred on: the middle of a top pane title.
const TITLEBAR_CENTRE_Y: f32 = PANE_INSET + PANE_TITLE_HEIGHT / 2.0;
/// Size of macOS's traffic light buttons and the distance between the left
/// edges of neighbouring ones.
const TRAFFIC_LIGHT_SIZE: f32 = 14.0;
const TRAFFIC_LIGHT_PITCH: f32 = 23.0;
/// Where the traffic lights sit, from the window's top-left corner.
const TRAFFIC_LIGHTS_X: f32 = 8.0 + TAB_PADDING_X;
const TRAFFIC_LIGHTS_Y: f32 = TITLEBAR_CENTRE_Y - TRAFFIC_LIGHT_SIZE / 2.0;
/// Space between the traffic lights, the sidebar toggle and the pane title.
const TITLEBAR_GAP: f32 = 21.0;
/// The sidebar toggle, just right of the traffic lights and level with
/// them. Its glyph is inset from its hover background, so the background
/// starts that much before the gap ends.
const SIDEBAR_TOGGLE_SIZE: f32 = 26.0;
const SIDEBAR_TOGGLE_GLYPH_INSET: f32 = (SIDEBAR_TOGGLE_SIZE - 16.0) / 2.0;
const SIDEBAR_TOGGLE_X: f32 =
    TRAFFIC_LIGHTS_X + 2.0 * TRAFFIC_LIGHT_PITCH + TRAFFIC_LIGHT_SIZE + TITLEBAR_GAP - SIDEBAR_TOGGLE_GLYPH_INSET;
const SIDEBAR_TOGGLE_Y: f32 = TITLEBAR_CENTRE_Y - SIDEBAR_TOGGLE_SIZE / 2.0;
/// Pane title icons, sized to match the sidebar header's icons.
const TITLE_ICON_SIZE: f32 = 14.0;
/// The sidebar header, whose buttons line up with the traffic lights.
const SIDEBAR_HEADER_HEIGHT: f32 = 38.0;
/// With the sidebar hidden, the top-left pane title starts this far from
/// the window's left edge, clear of the traffic lights and the toggle.
const TITLE_START_WITHOUT_SIDEBAR: f32 = SIDEBAR_TOGGLE_X + SIDEBAR_TOGGLE_SIZE - SIDEBAR_TOGGLE_GLYPH_INSET + TITLEBAR_GAP;
/// Width of the fade over the end of long tab titles.
const TAB_FADE_WIDTH: f32 = 12.0;
/// Space kept clear for a tab's close button while the row is hovered.
const CLOSE_BUTTON_ROOM: f32 = 28.0;
/// Space kept clear for a tab's ⌘N badge while ⌘ is held.
const SHORTCUT_BADGE_ROOM: f32 = 36.0;
const DIFF_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Gap between the pane box and the window edges.
const PANE_INSET: f32 = 10.0;
const PANE_RADIUS: f32 = 8.0;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long an error from a failed action stays in the sidebar.
const ERROR_DURATION: Duration = Duration::from_secs(8);
/// How long a closed tab stays hidden while zellij still lists it, in case
/// the close failed.
const CLOSING_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a tab switched to stays shown as active while zellij still
/// lists another, in case the switch failed.
const SWITCHING_TIMEOUT: Duration = Duration::from_secs(2);
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Failed reads in a row after which a session is shown as not
/// responding. A read gives up after 2 s, so this is about 6 s of silence.
const STUCK_AFTER: u32 = 3;
/// How often a session that isn't responding is tried again.
const STUCK_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Listing the sessions normally takes a few tens of milliseconds. When
/// it keeps taking longer than this, a server is usually stuck and
/// holding up every zellij command.
const SLOW_LISTING: Duration = Duration::from_secs(1);
/// Slow listings in a row before the sidebar says so.
const SLOW_LISTINGS: u32 = 3;
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);
const RESIZE_REFRESH_DELAY: Duration = Duration::from_millis(150);
const CLICK_REFRESH_DELAY: Duration = Duration::from_millis(50);
/// How long the terminal must go without output after a layout change
/// before the frozen frame is replaced.
const LAYOUT_SETTLE: Duration = Duration::from_millis(50);
/// Longest a layout change keeps the frame frozen.
const LAYOUT_FREEZE_MAX: Duration = Duration::from_millis(400);
/// A grid resize this soon after a freeze ends is part of the same layout
/// change (title rows were added or removed), so it freezes too.
const LAYOUT_FOLLOW_UP: Duration = Duration::from_millis(1000);
/// Space between neighbouring pane boxes.
const PANE_GAP: f32 = 4.0;
/// Small enough that the corners don't clip pane content, which comes
/// within a few pixels of the box edge.
const PANE_CHROME_RADIUS: f32 = 4.0;
/// Pane titles, matching the single-pane title strip.
const PANE_TITLE_HEIGHT: f32 = 28.0;
/// Between a pane's title and its content: half a terminal line.
const PANE_TITLE_GAP: f32 = 8.0;
/// Width of the grab area over the gap between panes.
const PANE_HANDLE: f32 = 8.0;
/// Smallest a pane can be dragged to.
const PANE_MIN_COLUMNS: f32 = 8.0;
const PANE_MIN_ROWS: f32 = 2.0;

/// Move the edge after a pane to `target` (a grid column or row). Zellij
/// only resizes in steps, so step towards it until the next step would
/// take the edge further away.
fn resize_edge(session: &str, pane: (u64, bool, String), axis: EdgeAxis, target: usize) -> anyhow::Result<()> {
    let (id, is_plugin, qualified) = pane;
    let edge = || -> anyhow::Result<usize> {
        let panes = zellij::list_panes(session)?;
        let p = panes
            .iter()
            .find(|p| p.id == id && p.is_plugin == is_plugin)
            .ok_or_else(|| anyhow::anyhow!("pane {qualified} is gone"))?;
        Ok(match axis {
            EdgeAxis::Vertical => p.pane_x + p.pane_columns,
            EdgeAxis::Horizontal => p.pane_y + p.pane_rows,
        })
    };
    let border = match axis {
        EdgeAxis::Vertical => "right",
        EdgeAxis::Horizontal => "down",
    };
    let resize = |grow: bool| zellij::action(session, &["resize", if grow { "increase" } else { "decrease" }, border, "--pane-id", &qualified]);
    let mut at = edge()?;
    for _ in 0..50 {
        if at == target {
            break;
        }
        let grow = target > at;
        resize(grow)?;
        let now = edge()?;
        if now == at {
            break;
        }
        if (now > target) != (at > target) || now == target {
            // Crossed the target: keep whichever side is closer.
            if now.abs_diff(target) > at.abs_diff(target) {
                resize(!grow)?;
            }
            break;
        }
        at = now;
    }
    Ok(())
}

/// Where each pane's box goes in the active tab, and the slide towards
/// those places after a pane is created or closed.
#[derive(Default)]
struct PaneBoxes {
    /// The session and tab these boxes are for. Switching tabs doesn't slide.
    tab: Option<(String, u64)>,
    /// Each pane's box, relative to the terminal grid's origin.
    targets: HashMap<u64, Bounds<Pixels>>,
    /// When the slide started, and where each box started from.
    slide: Option<(Instant, HashMap<u64, Bounds<Pixels>>)>,
}

impl PaneBoxes {
    fn progress(&self) -> Option<f32> {
        let (start, _) = self.slide.as_ref()?;
        let t = start.elapsed().as_secs_f32() / PANE_SLIDE.as_secs_f32();
        (t < 1.0).then(|| ease_out(t))
    }

    /// Where a pane's box is drawn now.
    fn current(&self, id: u64) -> Option<Bounds<Pixels>> {
        let target = *self.targets.get(&id)?;
        match (self.progress(), self.slide.as_ref().and_then(|(_, from)| from.get(&id))) {
            (Some(t), Some(from)) => Some(lerp_bounds(*from, target, t)),
            _ => Some(target),
        }
    }

    /// Take the boxes for a new layout. If panes were created or closed,
    /// slide every box from where it is now. A new pane slides in from its
    /// far edge, away from the pane it was split from.
    fn update(&mut self, tab: (String, u64), targets: HashMap<u64, Bounds<Pixels>>) {
        let same_panes = targets.len() == self.targets.len() && targets.keys().all(|id| self.targets.contains_key(id));
        if self.tab.as_ref() != Some(&tab) || self.targets.is_empty() {
            *self = Self { tab: Some(tab), targets, slide: None };
            return;
        }
        if same_panes {
            if self.progress().is_none() {
                self.slide = None;
            }
            self.targets = targets;
            return;
        }
        let from = targets
            .iter()
            .map(|(&id, &target)| {
                let start = self.current(id).unwrap_or_else(|| {
                    let old = self.targets.values().find(|b| b.intersects(&target));
                    collapse_away_from(target, old)
                });
                (id, start)
            })
            .collect();
        self.targets = targets;
        self.slide = Some((Instant::now(), from));
    }
}

/// `target` shrunk to nothing against the edge furthest from `neighbour`.
fn collapse_away_from(target: Bounds<Pixels>, neighbour: Option<&Bounds<Pixels>>) -> Bounds<Pixels> {
    let (x, y) = (target.origin.x, target.origin.y);
    let (right, bottom) = (x + target.size.width, y + target.size.height);
    let flat = |x, y, w, h| Bounds::new(point(x, y), size(w, h));
    match neighbour {
        Some(n) if n.origin.y < y => flat(x, bottom, target.size.width, px(0.0)),
        Some(n) if n.origin.x + n.size.width > right && n.origin.x >= x => flat(x, y, px(0.0), target.size.height),
        Some(n) if n.origin.y + n.size.height > bottom && n.origin.y >= y => flat(x, y, target.size.width, px(0.0)),
        _ => flat(right, y, px(0.0), target.size.height),
    }
}

fn lerp_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>, t: f32) -> Bounds<Pixels> {
    let lerp = |a: Pixels, b: Pixels| a + (b - a) * t;
    Bounds::new(
        point(lerp(a.origin.x, b.origin.x), lerp(a.origin.y, b.origin.y)),
        size(lerp(a.size.width, b.size.width), lerp(a.size.height, b.size.height)),
    )
}

/// Fast at first, settling gently.
fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// How long the palette takes to fade in, and out.
const PALETTE_FADE_IN: Duration = Duration::from_millis(180);
const PALETTE_FADE_OUT: Duration = Duration::from_millis(100);
/// How long the ⌘N tab badges take to slide in or out.
const BADGE_SLIDE: Duration = Duration::from_millis(150);
/// How long ⌘ has to be held before the badges appear.
const BADGE_DELAY: Duration = Duration::from_millis(512);


/// How long tab rows take to slide aside during a drag.
const TAB_SHIFT: Duration = Duration::from_millis(150);

/// How long a new tab row takes to fade and slide in from the right, and
/// how far it slides.
const TAB_ENTER: Duration = Duration::from_millis(200);
const TAB_ENTER_OFFSET: f32 = 16.0;
/// The gap between tabs that arrive together, so they enter one by one.
const TAB_ENTER_STAGGER: Duration = Duration::from_millis(60);
/// How long a closed tab or session row takes to fade out.
const ROW_EXIT: Duration = Duration::from_millis(150);
/// How long a closed tab row's space then takes to close up, so the rows
/// below slide up into it.
const ROW_COLLAPSE: Duration = Duration::from_millis(150);
/// The gap between rows in the tab list (`gap_0p5`).
const ROW_GAP: f32 = 2.0;
/// How long the focused tab's highlight takes to slide to a new tab.
const FOCUS_SLIDE: Duration = Duration::from_millis(90);

fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let l = |a: f32, b: f32| a + (b - a) * t;
    Rgba { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: l(a.a, b.a) }
}

/// A row that has left the sidebar but is still fading out where it was.
struct Departed<T> {
    index: usize,
    item: T,
    since: Instant,
    /// The row's height when it left, if it closes up after fading.
    height: Option<f32>,
}

impl<T> Departed<T> {
    fn opacity(&self) -> f32 {
        1.0 - (self.since.elapsed().as_secs_f32() / ROW_EXIT.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// How far the row's space has closed up after fading, from 0.0 to 1.0.
    fn collapse(&self) -> f32 {
        let t = self.since.elapsed().saturating_sub(ROW_EXIT).as_secs_f32() / ROW_COLLAPSE.as_secs_f32();
        ease_out(t.clamp(0.0, 1.0))
    }

    fn lifetime(&self) -> Duration {
        if self.height.is_some() { ROW_EXIT + ROW_COLLAPSE } else { ROW_EXIT }
    }
}

/// Mix rows that are fading out back in at the positions they left from,
/// with their opacity and how far their space has closed up.
fn with_departed<'a, T>(rows: impl Iterator<Item = &'a T>, departed: &'a [Departed<T>]) -> Vec<(&'a T, f32)> {
    with_departed_rows(rows, departed).into_iter().map(|(r, d)| (r, d.map_or(1.0, |d| d.opacity()))).collect()
}

fn with_departed_rows<'a, T>(
    rows: impl Iterator<Item = &'a T>,
    departed: &'a [Departed<T>],
) -> Vec<(&'a T, Option<&'a Departed<T>>)> {
    let mut out: Vec<(&T, Option<&Departed<T>>)> = rows.map(|r| (r, None)).collect();
    let mut departed: Vec<_> = departed.iter().collect();
    departed.sort_by_key(|d| d.index);
    for d in departed {
        out.insert(d.index.min(out.len()), (&d.item, Some(d)));
    }
    out
}

/// How far a row is through entering, from 0.0 (hidden, off to the right)
/// to 1.0 (in place).
fn entrance_progress(start: Option<Instant>) -> f32 {
    let Some(start) = start else { return 1.0 };
    let elapsed = Instant::now().saturating_duration_since(start);
    ease_out(elapsed.as_secs_f32() / TAB_ENTER.as_secs_f32())
}

/// Tabs in `new` that weren't in `old`, in sidebar order. Nothing is new
/// on the first listing, so launching doesn't animate every tab.
fn arrived_tabs(old: &[Session], new: &[Session]) -> Vec<(String, u64)> {
    let ids = |ss: &[Session]| -> Vec<(String, Vec<u64>)> {
        ss.iter().map(|s| (s.name.clone(), s.tabs.iter().map(|t| t.id).collect())).collect()
    };
    arrived_tab_ids(&ids(old), &ids(new))
}

fn arrived_tab_ids(old: &[(String, Vec<u64>)], new: &[(String, Vec<u64>)]) -> Vec<(String, u64)> {
    if old.is_empty() {
        return vec![];
    }
    new.iter()
        .flat_map(|(name, tabs)| {
            let before = old.iter().find(|(o, _)| o == name).map(|(_, t)| t);
            tabs.iter()
                .filter(move |id| !before.is_some_and(|b| b.contains(id)))
                .map(move |&id| (name.clone(), id))
        })
        .collect()
}
/// The space between tab rows, matching `gap_0p5`.
const TAB_GAP: f32 = 2.0;

/// Where the row at index `i` ends up when the tab at `from` moves to `to`.
fn landing_index(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        return to;
    }
    let j = if i < from { i } else { i - 1 };
    if j < to { j } else { j + 1 }
}

struct Workspace {
    focus: FocusHandle,
    sidebar_view: gpui::Entity<SidebarView>,
    terminal_pane: gpui::Entity<TerminalPane>,
    /// Given to every terminal so it can wake the update loop.
    wake: terminal::Wake,
    /// Whether the window is the key window; polling slows down when not.
    window_active: bool,
    sessions: Vec<Session>,
    /// Bumped whenever the app changes `sessions` itself, so a session
    /// list fetched before the change doesn't undo it.
    edits: u64,
    /// Tabs box has asked zellij to close, hidden from session lists until
    /// zellij stops listing them, since a list pushed between the close
    /// request and the close itself would bring them back for a moment.
    closing: HashMap<(String, u64), Instant>,
    /// Each session's tab box last switched to, shown as active until
    /// zellij lists it so, since a list pushed before the switch reached
    /// the plugin would put the old tab back for a moment.
    switching: HashMap<String, (u64, Instant)>,
    /// Each session's ⌘T presses zellij hasn't opened a tab for yet, as
    /// the directory each should open in. They're sent one at a time: sent
    /// at once, they queue up in the server and time out.
    new_tabs: HashMap<String, VecDeque<Option<String>>>,
    /// Sessions with a task working through `new_tabs`.
    opening_tabs: HashSet<String>,
    /// How far each tab's font size is moved from the configured one by
    /// ⌘+ and ⌘−. Not saved, so every tab starts at 0 on launch.
    font_offsets: HashMap<(String, u64), f32>,
    /// Tab switches sent to zellij that haven't finished. Session lists
    /// are ignored meanwhile, as they may still show the old tab.
    tab_switches: usize,
    /// Sessions the app has started that zellij may not list yet.
    pending_sessions: HashSet<String>,
    /// Whether a session listing has been applied yet, so a blank session
    /// is only started when Box opens with none, not when the last closes.
    listed: bool,
    /// Pending sessions on remote hosts still being started there, which
    /// can't be attached to yet.
    creating: HashSet<String>,
    /// Project files for pending sessions, used when they're
    /// first attached.
    pending_projects: HashMap<String, std::path::PathBuf>,
    active: Option<String>,
    collapsed: HashSet<String>,
    terminals: HashMap<String, Arc<Terminal>>,
    /// Why the last session poll failed; cleared by the next one that works.
    poll_error: Option<String>,
    /// zellij couldn't be found, so the main area says how to install it.
    zellij_missing: bool,
    /// When the poll last read each session's tabs. Sessions other than
    /// the one on screen are only read every `BACKGROUND_POLL_INTERVAL`.
    last_read: HashMap<String, Instant>,
    /// How many reads of each session have failed in a row. A session at
    /// `STUCK_AFTER` is shown as not responding.
    failed_reads: HashMap<String, u32>,
    /// How many polls in a row zellij took longer than `SLOW_LISTING`
    /// just to list the sessions, and how long the last one took.
    slow_listings: (u32, Duration),
    /// An action the user asked for failed. Shown for a while, then cleared.
    error: Option<String>,
    sidebar_width: f32,
    sidebar_visible: bool,
    /// When the sidebar last started sliding in or out, and how open it
    /// was then (0 hidden, 1 shown).
    sidebar_slide: Option<(Instant, f32)>,
    pane_boxes: PaneBoxes,
    /// Each zoomed tab's panes as they were before the zoom, keyed by
    /// session and tab, so restoring can lay them out again at once.
    unzoomed: HashMap<(String, u64), Vec<zellij::Pane>>,
    /// Whether the sidebar edge is being dragged.
    resizing_sidebar: bool,
    /// The window's bounds as last reported, for saving with the sidebar width.
    window_bounds: WindowBounds,
    /// Bumped on each change to window state so only the last of a burst is saved.
    window_state_edits: usize,
    /// The pane divider being dragged, if any.
    pane_drag: Option<PaneDrag>,
    /// Left button went down on a top-edge pane title; dragging moves the window.
    dragging_title: bool,
    /// Tab under the mouse. Tracked here because gpui's hover styles don't
    /// change text colour: text is laid out before hover state is known.
    hovered_tab: Option<(String, u64)>,
    /// The sidebar row VoiceOver's cursor is on, whose hover-only buttons
    /// show as if it were hovered.
    a11y_row: Option<A11yRow>,
    /// ⌘ alone is held, so tab rows show their ⌘1–⌘9 shortcuts.
    cmd_held: bool,
    /// ⌘ alone is down right now; the badges wait BADGE_DELAY to follow.
    cmd_down: bool,
    /// Counts ⌘ presses and releases, so a release cancels a waiting
    /// badge timer.
    cmd_press: usize,
    /// When the badges last started sliding, and how far out they were.
    badge_slide: Option<(Instant, f32)>,
    /// The sidebar lists agent tabs by activity instead of by session.
    activity_view: bool,
    /// Whether the sidebar shows `box:debug`, toggled from the palette.
    debug_view: bool,
    palette: Option<Palette>,
    /// When the palette last started fading in or out, and how open it
    /// was then (0 hidden, 1 shown).
    palette_fade: Option<(Instant, f32)>,
    /// Whether the palette was open at the last render, to spot it
    /// opening or closing.
    palette_was_open: bool,
    /// A copy of the open palette, kept so it can fade out once closed.
    closing_palette: Option<Palette>,
    /// The palette's full height as last laid out, to unfold it to.
    palette_height: std::rc::Rc<std::cell::Cell<f32>>,
    /// Installed monospace fonts, found when the font picker first opens.
    fonts: Vec<SharedString>,
    /// The picker choice currently previewed, if it isn't saved.
    previewing: Option<palette::Choice>,
    context_menu: Option<ContextMenu>,
    /// Tabs whose current Done/Blocked state the user has looked at.
    /// Cleared when the tab goes back to working.
    seen: HashSet<(String, u64)>,
    /// The Done/Blocked state each tab was last in, so a notification is
    /// only sent when it changes.
    notified: HashMap<(String, u64), zellij::Activity>,
    /// Whether the dock icon currently shows the unseen-activity dot.
    dock_badge: bool,
    /// Agent tabs that worked and haven't been looked at since, so going
    /// idle counts as done rather than just idle.
    worked: HashSet<(String, u64)>,
    /// Agent pane titles of tabs as they were while last working. Agents
    /// that only report idle count as done once they stop, until a title
    /// change shows they started a new thread.
    worked_titles: HashMap<(String, u64), Vec<String>>,
    /// Window title set by the program in the visible terminal.
    title: Option<String>,
    /// Where the terminal grid was last painted.
    term_geometry: Rc<Cell<Option<terminal_view::Geometry>>>,
    /// Button held down over the terminal, for drag reports.
    mouse_button: Option<mouse::Button>,
    /// The URL under the mouse while Cmd is held, underlined and opened
    /// on click.
    hovered_link: Option<links::Link>,
    /// Text being composed by macOS text input (a dead key, the accent
    /// picker or an IME), shown at the cursor until it's committed.
    marked_text: Option<String>,
    /// The find bar, when it's open over the focused pane.
    find: Option<find::Find>,
    /// Scroll distance not yet sent, in lines. Trackpads scroll in pixels.
    scroll_lines: f32,
    started: Instant,
    spinner_frame: usize,
    /// Grid size the pane positions were last fetched for.
    grid_size: Option<(usize, usize)>,
    refresh_pending: bool,
    /// A split, close or resize is waiting for zellij's new pane
    /// positions. Until they arrive the old ones would put chrome in the
    /// wrong places, so none is drawn.
    layout_pending: bool,
    /// Height kept free of grid rows for pane titles.
    reserved_y: Pixels,
    /// The frame shown while a split, close or resize settles.
    frozen: Option<Frozen>,
    freezes: u64,
    last_output: Instant,
    /// Whether new output in the focused pane is read out while VoiceOver
    /// is on, toggled from the palette.
    announce_output: bool,
    announcer: terminal::announce::Announcer,
    announce_task: Option<gpui::Task<()>>,
    announce_via: announce::Via,
    /// The value of the terminal's live region: the last thing spoken.
    live_output: String,
    /// The last thing a program asked to have announced, and whether it
    /// should interrupt.
    program_announcement: (String, bool),
    /// The tree last on screen, to tell when its current item changes.
    program_tree: Option<Arc<osc508::tree::Tree>>,
    /// The last program's tree, which stays for a moment once it's gone.
    last_program: RefCell<semantic::Lingering>,
    /// Its live regions that have nothing new to say.
    settled: semantic::Settled,
    /// Waiting to say which dialog or panel the program's focus moved into.
    arrival_task: Option<gpui::Task<()>>,
    /// The names of the nodes the user is at in the program on screen.
    renames: semantic::Renames,
    /// The focused pane's cursor line and the caret's index in it, given
    /// to VoiceOver as the terminal's text so it echoes typing.
    cursor_line: Option<(String, usize)>,
    /// A newer cursor line waiting for typing to pause, since when, and
    /// the task that hands it over.
    pending_cursor_line: Option<Option<(String, usize)>>,
    cursor_line_since: Option<Instant>,
    cursor_line_task: Option<gpui::Task<()>>,
    last_unfreeze: Option<Instant>,
    /// The sidebar tab being dragged, if any.
    tab_drag: Option<TabDrag>,
    /// Tab rows sliding vertically: `(from, to, start)` offsets in pixels.
    tab_shifts: HashMap<(String, u64), (f32, f32, Instant)>,
    /// When each newly arrived tab row starts entering; may be in the future.
    tab_entrances: HashMap<(String, u64), Instant>,
    /// When each newly created session's row starts entering.
    session_entrances: HashMap<String, Instant>,
    /// The sessions as last drawn, to notice rows that have gone.
    drawn_sessions: Vec<Session>,
    departed_sessions: Vec<Departed<Session>>,
    departed_tabs: HashMap<String, Vec<Departed<zellij::Tab>>>,
    /// Where each sidebar tab row and the list holding them were last
    /// painted, in window coordinates.
    tab_bounds: Rc<RefCell<HashMap<(String, u64), Bounds<Pixels>>>>,
    tab_list_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where New Session and New Remote Session are, for their stand-ins
    /// at the end of the window (see `footer_proxies`).
    footer_bounds: [Rc<Cell<Bounds<Pixels>>>; 2],
    /// The tab whose row was last highlighted.
    drawn_focus: Option<(String, u64)>,
    /// The highlight sliding to the focused tab: where it started, relative
    /// to the list, and when.
    focus_slide: Option<(Bounds<Pixels>, Instant)>,
    /// Unstaged `(added, removed)` line counts for lazygit tabs, by cwd.
    diff_stats: HashMap<String, (usize, usize)>,
    /// Per session, the names of tabs whose project starts them suspended.
    /// Only these get a suspend button.
    start_suspended: HashMap<String, std::collections::HashSet<String>>,
    /// The `box:debug` tab on screen instead of the active session, if any.
    debug_tab: Option<debug_view::DebugTab>,
    debug_filter: debug_view::LogFilter,
    debug_log_scroll: gpui::ScrollHandle,
    sidebar_scroll: gpui::ScrollHandle,
    /// The focused tab changed and should be scrolled into view once its
    /// row has been painted.
    reveal_focus: bool,
    /// The log lines last shown, by their place in the log.
    debug_log_shown: Vec<u64>,
    /// Selected log lines, by their place in the log: where the selection
    /// started and where it ends now.
    debug_log_selection: Option<(u64, u64)>,
    debug_log_dragging: bool,
    /// The log's open dropdown, and the last one closed by clicking
    /// outside it.
    debug_log_menu: Option<debug_view::LogMenu>,
    debug_log_menu_closed: Option<(debug_view::LogMenu, Instant)>,
}

/// Which way a divider between panes runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EdgeAxis {
    /// Between panes side by side; dragged left and right.
    Vertical,
    /// Between panes stacked above each other; dragged up and down.
    Horizontal,
}

/// A divider between tiled panes that can be dragged to resize them.
#[derive(Clone, Debug)]
struct PaneEdge {
    axis: EdgeAxis,
    /// The grid column or row the panes after the edge start at.
    cell: usize,
    /// Panes ending at the edge (left of or above it).
    before: Vec<u64>,
    /// Panes starting at the edge (right of or below it).
    after: Vec<u64>,
    /// Where the drag handle goes, relative to the grid's origin.
    handle: Bounds<Pixels>,
}

/// A pane divider being dragged. Only box's chrome moves until the mouse
/// is released; then zellij resizes once.
struct PaneDrag {
    session: String,
    edge: PaneEdge,
    /// Mouse position along the drag axis when the drag started.
    start: Pixels,
    delta: Pixels,
    min_delta: Pixels,
    max_delta: Pixels,
    /// The mouse is up and zellij is resizing. The boxes stay where they
    /// were dropped until the new layout arrives, then slide to it.
    released: bool,
}

/// A sidebar tab drag in progress.
struct TabDrag {
    session: String,
    tab_id: u64,
    /// The index the tab would land at if dropped now.
    target: usize,
    /// Each row's unshifted top and height, as first seen during the drag.
    rows: HashMap<u64, (f32, f32)>,
}

/// A sidebar tab being dragged to a new position.
struct DraggedTab {
    session: String,
    tab_id: u64,
    icon: &'static str,
    badge: procinfo::Badge,
    name: String,
    width: f32,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(self.width))
            .flex()
            .items_center()
            .gap_2()
            .px(px(TAB_PADDING_X))
            .py_1()
            .rounded_full()
            .opacity(0.85)
            .bg(rgb(crate::config::theme().selected_tab_bg))
            .text_size(px(13.0))
            .text_color(rgb(crate::config::theme().tab_text_bright))
            .overflow_hidden()
            .whitespace_nowrap()
            .child(nerd_badge(self.icon, self.badge))
            .child(self.name.clone())
    }
}

/// A frame held on screen while zellij lays panes out again, so the
/// intermediate states aren't shown. The session list stays as it was,
/// keeping chrome in place, until the new one arrives and output settles.
struct Frozen {
    id: u64,
    snapshot: Arc<terminal::Snapshot>,
    since: Instant,
    /// The session list fetched after the change, applied on unfreezing.
    sessions: Option<(anyhow::Result<Vec<Session>>, u64)>,
}

impl Workspace {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Wake when any terminal has news, instead of polling. Each read
        // from a PTY sends a wake; they're drained in a batch per update.
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::unbounded::<()>();
        let wake: terminal::Wake = Arc::new(move || {
            let _ = wake_tx.unbounded_send(());
        });
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(busy) = this.read_with(cx, |this, _| this.any_visible_busy()) else { break };
                if busy {
                    // Animate spinners while waiting.
                    let timer = cx.background_executor().timer(SPINNER_INTERVAL);
                    futures::future::select(wake_rx.next(), timer).await;
                } else if wake_rx.next().await.is_none() {
                    break;
                }
                while wake_rx.try_recv().is_ok() {}
                let Ok(()) = this.update(cx, |this, cx| {
                    for term in this.terminals.values() {
                        term.rearm_wake();
                    }
                    this.handle_exited_client(cx);
                    this.handle_ui_events(cx);
                    let output = this.active_terminal().is_some_and(|t| t.take_dirty());
                    if output {
                        this.last_output = Instant::now();
                        this.take_program_announcements(cx);
                        this.observe_output(cx);
                    }
                    let mut dirty = false;
                    let frame = (this.started.elapsed().as_millis() / SPINNER_INTERVAL.as_millis()) as usize;
                    if frame != this.spinner_frame {
                        this.spinner_frame = frame;
                        dirty |= this.any_visible_busy();
                    }
                    if dirty {
                        cx.notify();
                    } else if output {
                        // Only the terminal changed: redraw without
                        // re-rendering the sidebar.
                        this.terminal_pane.update(cx, |_, cx| cx.notify());
                    }
                }) else {
                    break;
                };
            }
        })
        .detach();

        // Sessions push changes to their tabs through box's plugin (see
        // `zellij::events`), which are applied as they come. Sessions
        // without it are polled.
        let (changed_tx, mut changed_rx) = futures::channel::mpsc::unbounded::<()>();
        let enable_push = move || {
            let changed_tx = changed_tx.clone();
            if let Some(wasm) = plugin_path()
                && let Err(e) = zellij::events::enable(&wasm, move || {
                    let _ = changed_tx.unbounded_send(());
                })
            {
                eprintln!("box: push updates unavailable: {e:#}");
            }
        };
        let zellij_missing = zellij::locate().is_none();
        if !zellij_missing {
            enable_push();
        }
        zellij::reap_orphans();
        zellij::debug::start();
        // Ask again for trees that are overdue.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(()) = this.read_with(cx, |this, _| {
                    this.terminals.values().for_each(|t| t.poll_semantics());
                }) else {
                    break;
                };
            }
        })
        .detach();
        // Keep box:debug current while it's shown.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(debug_view::REFRESH).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.debug_tab.is_some() {
                        this.terminal_pane.update(cx, |_, cx| cx.notify());
                    }
                }) else {
                    break;
                };
            }
        })
        .detach();
        zellij::restore_remote_sessions();
        cx.on_app_quit(|_, _| {
            zellij::debug::event("box-quit", None, "");
            zellij::events::close_all();
            zellij::kill_clients();
            async {}
        })
        .detach();

        // Poll the session list: every second while the window is active,
        // every few seconds in the background. Checked each second so
        // coming back to the window refreshes within a second. Only the
        // session on screen has its tabs read every time; the others are
        // read every few seconds, since each one costs three zellij
        // processes talking to its server. A session that has stopped
        // answering is only tried every `STUCK_POLL_INTERVAL`. Sessions
        // that push their changes are never read this way.
        cx.spawn(async move |this, cx| {
            let mut last_poll: Option<Instant> = None;
            loop {
                // Without zellij there's nothing to poll: look for it each
                // second instead, so installing it is picked up right away.
                if this.read_with(cx, |this, _| this.zellij_missing).unwrap_or(false) {
                    let found = cx.background_executor().spawn(async { zellij::locate().is_some() }).await;
                    if found {
                        enable_push();
                        let Ok(()) = this.update(cx, |this, cx| {
                            this.zellij_missing = false;
                            cx.notify();
                        }) else {
                            break;
                        };
                    } else {
                        cx.background_executor().timer(POLL_INTERVAL).await;
                        continue;
                    }
                }
                let Ok((active, started, shown, last_read, stuck)) = this.read_with(cx, |this, _| {
                    let stuck: HashSet<String> =
                        this.sessions.iter().filter(|s| this.is_stuck(&s.name)).map(|s| s.name.clone()).collect();
                    (this.window_active, this.edits, this.active.clone(), this.last_read.clone(), stuck)
                }) else {
                    break;
                };
                let interval = if active { POLL_INTERVAL } else { BACKGROUND_POLL_INTERVAL };
                if last_poll.is_none_or(|t| t.elapsed() >= interval) {
                    last_poll = Some(Instant::now());
                    let due = move |name: &str| {
                        let every = if stuck.contains(name) {
                            STUCK_POLL_INTERVAL
                        } else if shown.as_deref() == Some(name) {
                            Duration::ZERO
                        } else {
                            BACKGROUND_POLL_INTERVAL
                        };
                        last_read.get(name).is_none_or(|t| t.elapsed() >= every)
                    };
                    let result = cx.background_executor().spawn(async move { zellij::poll_sessions_where(due) }).await;
                    let Ok(()) = this.update(cx, |this, cx| {
                        let result = result.map(|listing| {
                            this.note_poll(&listing);
                            listing.sessions
                        });
                        this.apply_sessions(result, started, cx)
                    }) else {
                        break;
                    };
                }
                let timer = cx.background_executor().timer(POLL_INTERVAL);
                if let futures::future::Either::Left((Some(()), _)) =
                    futures::future::select(changed_rx.next(), timer).await
                {
                    while changed_rx.try_recv().is_ok() {}
                    let Ok(()) = this.update(cx, |this, cx| {
                        let names: Vec<String> = this
                            .sessions
                            .iter()
                            .filter(|s| !this.pending_sessions.contains(&s.name))
                            .map(|s| s.name.clone())
                            .collect();
                        let sessions = zellij::pushed_sessions(&names);
                        this.apply_sessions(Ok(sessions), this.edits, cx)
                    }) else {
                        break;
                    };
                }
            }
        })
        .detach();

        // Count unstaged changes in the repos lazygit tabs are open in.
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(dirs) = this.read_with(cx, |this, _| this.lazygit_dirs()) else { break };
                let stats = cx
                    .background_executor()
                    .spawn(async move { dirs.into_iter().filter_map(|d| diff_stat(&d).map(|s| (d, s))).collect() })
                    .await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.diff_stats != stats {
                        this.diff_stats = stats;
                        cx.notify();
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(DIFF_POLL_INTERVAL).await;
            }
        })
        .detach();

        // Apply changes to the config file without a restart.
        // The file is read on a background thread so a slow disk can't
        // stall the UI.
        cx.spawn(async move |this, cx| {
            let mut last = cx.background_executor().spawn(async { config::modified() }).await;
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let changed = cx
                    .background_executor()
                    .spawn(async move {
                        let modified = config::modified();
                        if modified != last {
                            config::load();
                        }
                        modified
                    })
                    .await;
                if changed != last {
                    last = changed;
                    let Ok(()) = this.update(cx, |_, cx| cx.notify()) else { break };
                }
            }
        })
        .detach();

        // Jump to the tab of a clicked notification.
        let mut clicks = notify::init();
        if config::get().notifications {
            notify::request_permission();
        }
        cx.spawn(async move |this, cx| {
            while let Some((session, tab_id)) = clicks.next().await {
                let Ok(()) = this.update(cx, |this, cx| {
                    let exists = this.sessions.iter().any(|s| s.name == session && s.tabs.iter().any(|t| t.id == tab_id));
                    cx.activate(true);
                    if exists {
                        this.dispatch(Action::SelectTab { session, tab_id }, cx);
                    }
                }) else {
                    break;
                };
            }
        })
        .detach();

        cx.observe_window_bounds(window, |this, window, cx| {
            this.window_bounds = window.window_bounds();
            this.save_window_state(cx);
        })
        .detach();

        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if !this.window_active {
                this.cmd_down = false;
                this.cmd_press += 1;
            }
            if !this.window_active && this.cmd_held {
                this.set_cmd_held(false);
                cx.notify();
            }
            if let Some(term) = this.active_terminal() {
                term.report_focus(this.window_active);
            }
        })
        .detach();

        // Switch between the light and dark themes with the system.
        config::set_mode(appearance_mode(window.appearance()));
        cx.observe_window_appearance(window, |_, window, cx| {
            config::set_mode(appearance_mode(window.appearance()));
            cx.notify();
        })
        .detach();

        // The sidebar shows workspace state, so it re-renders whenever the
        // workspace is notified. Terminal output notifies `terminal_pane`
        // instead, which redraws the window without that.
        let this = cx.weak_entity();
        let sidebar_view = cx.new(|_| SidebarView { workspace: this.clone() });
        let terminal_pane = cx.new(|_| TerminalPane { workspace: this });
        cx.observe_self(|this, cx| this.sidebar_view.update(cx, |_, cx| cx.notify())).detach();

        Self {
            focus: cx.focus_handle(),
            sidebar_view,
            terminal_pane,
            wake,
            window_active: true,
            sessions: vec![],
            edits: 0,
            closing: HashMap::new(),
            switching: HashMap::new(),
            new_tabs: HashMap::new(),
            opening_tabs: HashSet::new(),
            font_offsets: HashMap::new(),
            tab_switches: 0,
            pending_sessions: HashSet::new(),
            listed: false,
            creating: HashSet::new(),
            pending_projects: HashMap::new(),
            active: None,
            collapsed: HashSet::new(),
            terminals: HashMap::new(),
            poll_error: None,
            zellij_missing,
            last_read: HashMap::new(),
            failed_reads: HashMap::new(),
            slow_listings: (0, Duration::ZERO),
            error: None,
            sidebar_width: window_state::load()
                .and_then(|s| s.sidebar_width)
                .map_or(SIDEBAR_WIDTH, |w| w.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)),
            window_bounds: window.window_bounds(),
            window_state_edits: 0,
            sidebar_visible: true,
            sidebar_slide: None,
            pane_boxes: PaneBoxes::default(),
            unzoomed: HashMap::new(),
            resizing_sidebar: false,
            pane_drag: None,
            dragging_title: false,
            hovered_tab: None,
            a11y_row: None,
            cmd_held: false,
            cmd_down: false,
            cmd_press: 0,
            badge_slide: None,
            activity_view: false,
            debug_view: window_state::load().is_some_and(|s| s.debug_view),
            palette: None,
            palette_fade: None,
            palette_was_open: false,
            closing_palette: None,
            palette_height: Default::default(),
            fonts: Vec::new(),
            previewing: None,
            context_menu: None,
            seen: HashSet::new(),
            notified: HashMap::new(),
            dock_badge: false,
            worked: HashSet::new(),
            worked_titles: HashMap::new(),
            title: None,
            term_geometry: Rc::new(Cell::new(None)),
            mouse_button: None,
            hovered_link: None,
            marked_text: None,
            find: None,
            scroll_lines: 0.0,
            started: Instant::now(),
            spinner_frame: 0,
            grid_size: None,
            refresh_pending: false,
            layout_pending: false,
            reserved_y: px(0.0),
            frozen: None,
            freezes: 0,
            last_output: Instant::now(),
            announce_output: true,
            announcer: Default::default(),
            announce_task: None,
            announce_via: announce::Via::from_env(),
            program_announcement: Default::default(),
            program_tree: None,
            last_program: RefCell::default(),
            settled: Default::default(),
            arrival_task: None,
            renames: Default::default(),
            live_output: String::new(),
            cursor_line: None,
            pending_cursor_line: None,
            cursor_line_since: None,
            cursor_line_task: None,
            last_unfreeze: None,
            tab_drag: None,
            tab_shifts: HashMap::new(),
            tab_entrances: HashMap::new(),
            session_entrances: HashMap::new(),
            drawn_sessions: Vec::new(),
            departed_sessions: Vec::new(),
            departed_tabs: HashMap::new(),
            tab_bounds: Rc::default(),
            tab_list_bounds: Rc::default(),
            footer_bounds: Default::default(),
            drawn_focus: None,
            focus_slide: None,
            diff_stats: HashMap::new(),
            start_suspended: HashMap::new(),
            debug_tab: None,
            debug_filter: debug_view::LogFilter::default(),
            debug_log_scroll: gpui::ScrollHandle::new(),
            sidebar_scroll: gpui::ScrollHandle::new(),
            reveal_focus: false,
            debug_log_shown: Vec::new(),
            debug_log_selection: None,
            debug_log_dragging: false,
            debug_log_menu: None,
            debug_log_menu_closed: None,
        }
    }

    /// Record what a poll found out about zellij's health: when each
    /// session was read, which reads failed, and how long listing took.
    fn note_poll(&mut self, listing: &zellij::Listing) {
        let now = Instant::now();
        let listed = |name: &String| listing.sessions.iter().any(|s| &s.name == name);
        self.last_read.retain(|name, _| listed(name));
        self.failed_reads.retain(|name, _| listed(name));
        for s in listing.sessions.iter().filter(|s| !s.skipped) {
            self.last_read.insert(s.name.clone(), now);
            if s.stale {
                *self.failed_reads.entry(s.name.clone()).or_default() += 1;
            } else {
                self.failed_reads.remove(&s.name);
            }
        }
        if let Some(took) = listing.took {
            self.slow_listings = if took >= SLOW_LISTING { (self.slow_listings.0 + 1, took) } else { (0, took) };
        }
        self.publish_debug();
    }

    /// Whether a session's server has stopped answering.
    fn is_stuck(&self, session: &str) -> bool {
        self.failed_reads.get(session).is_some_and(|&n| n >= STUCK_AFTER)
    }

    /// A note for the sidebar when zellij keeps being slow to list the
    /// sessions. A server that has stopped accepting connections slows
    /// down every zellij command, and zellij then lists its session as
    /// exited, so it can't be pointed out by name.
    fn slow_zellij_note(&self) -> Option<String> {
        let (count, took) = self.slow_listings;
        (count >= SLOW_LISTINGS).then(|| {
            format!(
                "Zellij is slow to respond ({:.1} s to list sessions). A session's server may be stuck: look for \
                 one `zellij ls` lists as exited whose server is still running.",
                took.as_secs_f32()
            )
        })
    }

    /// Apply a session list fetched after edit number `started`. A list
    /// fetched before a later edit is dropped, since it would undo it.
    fn apply_sessions(&mut self, result: anyhow::Result<Vec<Session>>, started: u64, cx: &mut Context<Self>) {
        let dropped = if started != self.edits {
            Some("list.dropped.stale")
        } else if self.frozen.is_some() {
            Some("list.dropped.frozen")
        } else if self.tab_switches > 0 {
            Some("list.dropped.tab-switch")
        } else {
            None
        };
        if let Some(why) = dropped {
            zellij::debug::count(why);
            return;
        }
        self.apply_sessions_now(result, cx);
        self.publish_debug();
    }

    /// Give the diagnostics (see `zellij::debug`) what only the app knows.
    fn publish_debug(&self) {
        let now = Instant::now();
        let mut sessions: Vec<zellij::debug::AppSession> = self
            .sessions
            .iter()
            .map(|s| zellij::debug::AppSession {
                name: s.name.clone(),
                tabs: s.tabs.len(),
                panes: s.tabs.iter().map(|t| t.panes.len()).sum(),
                pending: self.pending_sessions.contains(&s.name),
                stale: s.stale,
                failed_reads: self.failed_reads.get(&s.name).copied().unwrap_or(0),
                stuck: self.is_stuck(&s.name),
                last_read_secs_ago: self.last_read.get(&s.name).map(|t| now.duration_since(*t).as_secs_f64()),
            })
            .collect();
        sessions.sort_by(|a, b| a.name.cmp(&b.name));
        zellij::debug::set_app(zellij::debug::AppState {
            active: self.active.clone(),
            window_active: self.window_active,
            edits: self.edits,
            tab_switches_in_flight: self.tab_switches,
            frozen: self.frozen.is_some(),
            poll_error: self.poll_error.clone(),
            error: self.error.clone(),
            slow_zellij_note: self.slow_zellij_note(),
            sessions,
        });
    }

    fn apply_sessions_now(&mut self, result: anyhow::Result<Vec<Session>>, cx: &mut Context<Self>) {
        match result {
            Ok(mut sessions) => {
                self.poll_error = None;
                self.pending_sessions.retain(|name| !sessions.iter().any(|s| &s.name == name));
                // Keep the last tabs we saw for a session that couldn't be
                // read this time, or wasn't asked for, rather than showing
                // it empty.
                for session in sessions.iter_mut().filter(|s| s.stale || s.skipped) {
                    if let Some(old) = self.sessions.iter().find(|s| s.name == session.name) {
                        session.tabs = old.tabs.clone();
                    }
                }
                self.closing.retain(|(name, id), since| {
                    since.elapsed() < CLOSING_TIMEOUT
                        && sessions.iter().find(|s| &s.name == name).is_some_and(|s| {
                            s.stale || s.skipped || s.tabs.iter().any(|t| t.id == *id)
                        })
                });
                for session in &mut sessions {
                    session.tabs.retain(|t| !self.closing.contains_key(&(session.name.clone(), t.id)));
                }
                self.switching.retain(|name, (id, since)| {
                    let Some(session) = sessions.iter_mut().find(|s| &s.name == name) else { return false };
                    if since.elapsed() >= SWITCHING_TIMEOUT || !session.tabs.iter().any(|t| t.id == *id) {
                        return false;
                    }
                    if session.stale || session.skipped {
                        return true;
                    }
                    if session.tabs.iter().any(|t| t.active && t.id == *id) {
                        return false;
                    }
                    for tab in &mut session.tabs {
                        tab.active = tab.id == *id;
                    }
                    true
                });
                for name in &self.pending_sessions {
                    sessions.push(Session { name: name.clone(), tabs: vec![], stale: false, skipped: false });
                }
                // zellij's listing order isn't stable, so keep sessions in the
                // order we first saw them and append new ones at the end.
                let known = |name: &str| self.sessions.iter().position(|s| s.name == name);
                sessions.sort_by_key(|s| known(&s.name).unwrap_or(usize::MAX));
                let now = Instant::now();
                let mut next: HashMap<String, Instant> = HashMap::new();
                if !self.sessions.is_empty() {
                    for s in sessions.iter().filter(|s| known(&s.name).is_none()) {
                        self.session_entrances.insert(s.name.clone(), now);
                        next.insert(s.name.clone(), now + TAB_ENTER_STAGGER);
                    }
                }
                for key in arrived_tabs(&self.sessions, &sessions) {
                    // Queue after the session's row and any of its tabs still
                    // waiting to enter.
                    let start = *next.entry(key.0.clone()).or_insert_with(|| {
                        self.tab_entrances
                            .iter()
                            .filter(|((s, _), start)| *s == key.0 && **start > now)
                            .map(|(_, &start)| start)
                            .chain(self.session_entrances.get(&key.0).copied().filter(|&start| start > now))
                            .map(|start| start + TAB_ENTER_STAGGER)
                            .max()
                            .unwrap_or(now)
                    });
                    next.insert(key.0.clone(), start + TAB_ENTER_STAGGER);
                    self.tab_entrances.insert(key, start);
                }
                self.sessions = sessions;
                for s in &self.sessions {
                    // A new session's project file may not be written yet,
                    // so only remember sessions that have one.
                    if !self.start_suspended.contains_key(&s.name) {
                        let tabs = zellij::start_suspended_tabs(&s.name);
                        if !tabs.is_empty() {
                            self.start_suspended.insert(s.name.clone(), tabs);
                        }
                    }
                }
                if self.active.is_none()
                    && let Some(first) = self.sessions.first()
                {
                    let name = first.name.clone();
                    self.activate(&name, cx);
                }
                if !self.listed {
                    self.listed = true;
                    if self.sessions.is_empty() {
                        self.start_session(None, cx);
                    }
                }
                self.update_seen();
            }
            Err(e) => self.poll_error = Some(env::missing_zellij().unwrap_or_else(|| e.to_string())),
        }
        // A tab may have become busy; the update loop needs to start
        // animating its spinner.
        (self.wake)();
        cx.notify();
    }

    /// Show an error from something the user did, long enough to read.
    fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ERROR_DURATION).await;
            let _ = this.update(cx, |this, cx| {
                if this.error.as_ref() == Some(&message) {
                    this.error = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Run a zellij action in the background, then refresh the sidebar.
    fn run_action(&mut self, session: &str, args: Vec<String>, cx: &mut Context<Self>) {
        self.run_actions(session, vec![args], cx);
    }

    /// Run zellij actions one after another in the background, then refresh
    /// the sidebar.
    fn run_actions(&mut self, session: &str, actions: Vec<Vec<String>>, cx: &mut Context<Self>) {
        let session = session.to_string();
        let started = self.edits;
        let freeze = self.frozen.as_ref().map(|f| f.id);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    for args in &actions {
                        let args: Vec<&str> = args.iter().map(String::as_str).collect();
                        zellij::action(&session, &args)?;
                    }
                    zellij::refresh_sessions()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.layout_pending = false;
                this.settle(freeze, result, started, cx);
            });
        })
        .detach();
    }

    /// Directories of every tab running lazygit, without duplicates.
    fn lazygit_dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> =
            self.sessions.iter().flat_map(|s| &s.tabs).filter_map(lazygit_dir).map(str::to_string).collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }

    /// Working directory of the focused pane in a session's active tab. New
    /// panes and tabs open here; otherwise zellij would use the app's cwd.
    fn focused_cwd(&self, session: &str) -> Option<String> {
        let session = self.sessions.iter().find(|s| s.name == session)?;
        let tab = session.tabs.iter().find(|t| t.active)?;
        tab.focused_pane()?.pane_cwd.clone()
    }

    /// The tab's activity, counting an idle agent as done only if it
    /// worked in its current thread.
    fn tab_activity(&self, session: &str, tab: &zellij::Tab) -> Option<zellij::Activity> {
        resolve_activity(tab.activity()?, self.worked_titles.get(&(session.to_string(), tab.id)), &tab.agent_titles())
    }

    /// Forget tabs that went back to working or disappeared, and mark the
    /// tab on screen as seen.
    fn update_seen(&mut self) {
        let sessions = &self.sessions;
        let exists = |name: &str, id: u64| sessions.iter().filter(|s| s.name == name).flat_map(|s| &s.tabs).any(|t| t.id == id);
        self.worked_titles.retain(|(name, id), _| exists(name, *id));
        self.worked.retain(|(name, id)| exists(name, *id));
        for s in sessions {
            for t in &s.tabs {
                if t.activity() == Some(zellij::Activity::Working) {
                    self.worked.insert((s.name.clone(), t.id));
                    let titles = t.agent_titles().into_iter().map(str::to_string).collect();
                    self.worked_titles.insert((s.name.clone(), t.id), titles);
                }
            }
        }
        let finished = |this: &Self, s: &str, t: &zellij::Tab| {
            matches!(this.tab_activity(s, t), Some(zellij::Activity::Done | zellij::Activity::Blocked))
        };
        let seen: HashSet<_> = self
            .sessions
            .iter()
            .flat_map(|s| s.tabs.iter().filter(|t| finished(self, &s.name, t)).map(|t| (s.name.clone(), t.id)))
            .collect();
        self.seen.retain(|key| seen.contains(key));
        self.notified.retain(|key, _| seen.contains(key));
        if let Some((session, tab)) = self.active_tab()
            && finished(self, session, tab)
        {
            let key = (session.to_string(), tab.id);
            self.worked.remove(&key);
            if self.seen.insert(key.clone()) {
                notify::remove(&key.0, key.1);
            }
        }
        self.send_notifications();
        let unseen = self.sessions.iter().any(|s| {
            s.tabs.iter().any(|t| finished(self, &s.name, t) && !self.seen.contains(&(s.name.clone(), t.id)))
        });
        if unseen != self.dock_badge {
            self.dock_badge = unseen;
            dock::set_badge(unseen);
        }
    }

    /// Post a notification for each tab that has just become Done or
    /// Blocked while Box is in the background.
    fn send_notifications(&mut self) {
        let enabled = config::get().notifications;
        let mut posts = vec![];
        for s in &self.sessions {
            for t in &s.tabs {
                let Some(activity @ (zellij::Activity::Done | zellij::Activity::Blocked)) = self.tab_activity(&s.name, t) else {
                    continue;
                };
                let key = (s.name.clone(), t.id);
                let previous = self.notified.get(&key).copied();
                if previous != Some(activity) {
                    zellij::debug::event(
                        "notify",
                        Some(&s.name),
                        format!(
                            "tab {} {activity:?} seen={} window_active={} enabled={enabled}",
                            t.id,
                            self.seen.contains(&key),
                            self.window_active
                        ),
                    );
                }
                if notify::should_notify(previous, activity, self.seen.contains(&key), self.window_active, enabled) {
                    let body = match (activity, t.alert()) {
                        (zellij::Activity::Done, _) => "Done",
                        (_, Some(zellij::Alert::Failed)) => "Failed",
                        (_, Some(zellij::Alert::Permission)) => "Needs permission",
                        (_, Some(zellij::Alert::Auth)) => "Needs you to sign in",
                        (_, Some(zellij::Alert::Question)) => "Has a question",
                        _ => "Needs you",
                    };
                    let agent = self.worked_titles.get(&key).and_then(|titles| titles.first()).cloned();
                    let body = match agent {
                        Some(agent) => format!("{body}: {agent}"),
                        None => body.to_string(),
                    };
                    posts.push((s.name.clone(), t.id, format!("{} › {}", s.name, t.name), body));
                }
                self.notified.insert(key, activity);
            }
        }
        for (session, tab_id, title, body) in posts {
            notify::post(&session, tab_id, &title, &body);
        }
    }

    /// The program on screen that describes itself with OSC 508, if any.
    fn focused_program(&self) -> Option<semantic::Program> {
        if self.debug_tab.is_some() {
            return None;
        }
        let program = semantic::Program::in_band(self.active_terminal()?);
        self.last_program.borrow_mut().keep(self.active.as_deref()?, program, Instant::now())
    }

    /// Where the focused program's cells are in the window, for its nodes'
    /// bounds.
    fn program_cells(&self, scale: f32) -> Option<semantic::Cells> {
        let g = self.term_geometry.get()?;
        let cursor = self.active_terminal()?.cursor_position().0;
        // Trees come from the multiplexer, so they cover the whole grid.
        let (x, y, cols, rows) = (0, 0, g.cols, g.rows);
        let region = self.painted_regions().and_then(|rs| rs.into_iter().find(|r| (r.rect.x, r.rect.y) == (x, y)));
        let (dx, dy) = region.map_or((px(0.0), px(0.0)), |r| (r.offset_x, r.offset_y));
        let device = |p: Pixels| f64::from(f32::from(p) * scale);
        Some(semantic::Cells {
            x: device(g.origin.x + g.cell_width * x as f32 + dx),
            y: device(g.origin.y + g.line_height * y as f32 + dy),
            width: device(g.cell_width),
            height: device(g.line_height),
            cols: cols as i32,
            rows: rows as i32,
            cursor_row: cursor as i32 - y as i32,
        })
    }

    /// Tells every program whether anything is reading accessibility
    /// trees, so they only send them when something is.
    fn update_program_demand(&self, window: &Window) {
        let wanted = window.is_a11y_active() || semantic::always_wanted();
        for (session, term) in &self.terminals {
            term.set_semantics_wanted(wanted);
            for line in term.take_semantic_log() {
                zellij::debug::event("osc508", Some(session), format!("in-band: {line}"));
            }
        }
    }

    /// Takes what programs asked to have announced, keeping what came from
    /// the one on screen, along with the item its user moved to.
    fn take_program_announcements(&mut self, cx: &mut Context<Self>) {
        let mut said = vec![];
        for (session, term) in &self.terminals {
            let taken = term.take_semantic_announcements();
            if self.active.as_ref() == Some(session) {
                said = taken;
            }
        }
        let program = self.focused_program();
        if let Some(wait) = self.renames.update(program.as_ref(), Instant::now(), announce::since_key()) {
            cx.spawn(async move |this, cx| {
                let mut wait = Some(wait);
                while let Some(time) = wait {
                    cx.background_executor().timer(time).await;
                    let held = this.update(cx, |this, cx| {
                        let (program, now) = (this.focused_program(), Instant::now());
                        let held = this.renames.hold(program.as_ref(), now, announce::since_key());
                        if held.is_none()
                            && let Some(text) = this.renames.say(program.as_ref(), now)
                        {
                            this.program_announcement = (announce::next_live_value(&this.program_announcement.0, &text), false);
                            cx.notify();
                        }
                        held
                    });
                    wait = held.ok().flatten();
                }
            })
            .detach();
        }
        let tree = program.map(|p| p.tree);
        let moved = self.program_tree.as_deref().zip(tree.as_deref()).and_then(|(old, new)| semantic::moved_to(old, new));
        let moved = moved.filter(|_| !self.renames.suggests());
        let arrival = tree.as_deref().and_then(|new| semantic::arrival(self.program_tree.as_deref(), new));
        let arrival = arrival.and_then(|a| if self.renames.suggests() { a.without_item() } else { Some(a) });
        self.program_tree = tree;
        if let Some(arrival) = arrival {
            // VoiceOver cuts off an announcement when it starts on the node
            // that has the focus. One that comes once it has started waits its
            // turn. After 300 ms it sometimes says nothing.
            self.arrival_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let _ = this.update(cx, |this, cx| {
                    let Some(text) = this.program_tree.as_deref().and_then(|t| semantic::introduce(t, arrival)) else { return };
                    if arrival.has_item() {
                        this.renames.said_item(this.focused_program().as_ref(), Instant::now());
                    }
                    this.program_announcement = (announce::next_live_value(&this.program_announcement.0, &text), false);
                    cx.notify();
                });
            }));
        }
        if said.is_empty() && moved.is_none() {
            return;
        }
        // Moving interrupts, as it does when the focus moves.
        let assertive = moved.is_some() || said.iter().any(|a| a.assertive);
        let text = moved.into_iter().chain(said.into_iter().map(|a| a.text)).collect::<Vec<_>>().join("\n");
        // Not logged, unlike Box's own announcements (§12.4).
        self.program_announcement = (announce::next_live_value(&self.program_announcement.0, &text), assertive);
    }

    fn active_tab(&self) -> Option<(&str, &zellij::Tab)> {
        if self.debug_tab.is_some() {
            return None;
        }
        let name = self.active.as_deref()?;
        let session = self.sessions.iter().find(|s| s.name == name)?;
        Some((name, session.tabs.iter().find(|t| t.active)?))
    }

    /// The active tab's font size, after its offset.
    fn font_size(&self) -> f32 {
        let base = crate::config::get().font_size;
        let offset = self
            .active_tab()
            .and_then(|(s, t)| self.font_offsets.get(&(s.to_string(), t.id)))
            .copied()
            .unwrap_or(0.0);
        crate::config::offset_size(base, offset)
    }

    /// Which font size commands would change the active tab's size.
    fn font_size_changes(&self) -> commands::FontSizeChanges {
        if self.active_tab().is_none() {
            return commands::FontSizeChanges::default();
        }
        let (base, size) = (crate::config::get().font_size, self.font_size());
        commands::FontSizeChanges {
            increase: size < crate::config::MAX_FONT_SIZE,
            decrease: size > crate::config::MIN_FONT_SIZE,
            reset: size != base,
        }
    }

    /// Move the active tab's font size by `delta`, or back to the
    /// configured size with `None`.
    fn change_font_size(&mut self, delta: Option<f32>, cx: &mut Context<Self>) {
        let Some(key) = self.active_tab().map(|(s, t)| (s.to_string(), t.id)) else { return };
        match delta {
            Some(delta) => {
                let base = crate::config::get().font_size;
                let offset = self.font_offsets.get(&key).copied().unwrap_or(0.0);
                let offset = crate::config::step_offset(base, offset, delta);
                if offset == 0.0 {
                    self.font_offsets.remove(&key);
                } else {
                    self.font_offsets.insert(key, offset);
                }
            }
            None => {
                self.font_offsets.remove(&key);
            }
        }
        cx.notify();
        self.terminal_pane.update(cx, |_, cx| cx.notify());
    }

    fn move_focus(&mut self, direction: &str, cx: &mut Context<Self>) {
        let Some(session) = self.active.clone() else { return };
        self.run_actions(&session, vec![vec!["move-focus".into(), direction.into()]], cx);
    }

    /// Split a pane in the active tab (the focused one if `pane_id` is
    /// `None`) and focus the new pane. Zellij can only split right or
    /// down, so left and up split and then move the new pane over.
    fn split_pane(&mut self, pane_id: Option<u64>, direction: &str, cx: &mut Context<Self>) {
        let Some(session) = self.active.clone() else { return };
        let (split, then_move) = match direction {
            "right" | "down" => (direction, None),
            "left" => ("right", Some("left")),
            "up" => ("down", Some("up")),
            _ => return,
        };
        let target = pane_id.and_then(|id| {
            let (_, tab) = self.active_tab()?;
            tab.panes.iter().find(|p| p.id == id && !p.is_plugin)
        });
        let cwd = match target {
            Some(pane) => pane.pane_cwd.clone(),
            None => self.focused_cwd(&session),
        };
        let target = target.map(|p| p.id);
        let mut new_pane = vec!["new-pane".to_string(), "--direction".into(), split.into()];
        if let Some(cwd) = cwd {
            new_pane.extend(["--cwd".into(), cwd]);
        }
        self.freeze(cx);
        if let Some(target) = target {
            // Zellij places new panes by the user's focus, which a separate
            // focus-pane-id doesn't reliably move first, so issue the split
            // from the target pane itself.
            new_pane.push("--near-current-pane".into());
            let started = self.edits;
            let freeze = self.frozen.as_ref().map(|f| f.id);
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let args: Vec<&str> = new_pane.iter().map(String::as_str).collect();
                        let created = zellij::action_from_pane(&session, target, &args)?;
                        let created = created.trim();
                        if !created.is_empty() {
                            zellij::focus_new_pane(&session, created)?;
                        }
                        if let Some(dir) = then_move {
                            zellij::action(&session, &["move-pane", dir])?;
                        }
                        zellij::refresh_sessions()
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.layout_pending = false;
                    this.settle(freeze, result, started, cx);
                });
            })
            .detach();
            return;
        }
        let mut actions = vec![new_pane];
        if let Some(dir) = then_move {
            actions.push(vec!["move-pane".into(), dir.into()]);
        }
        self.run_actions(&session, actions, cx);
    }

    /// Close a pane in the active tab, or the whole tab if it's the tab's
    /// last terminal pane (plugin panes alone would otherwise keep it
    /// open). With no `pane_id` zellij picks the focused pane: box's idea
    /// of focus lags clicks in the terminal until the next poll.
    fn close_pane(&mut self, pane_id: Option<String>, cx: &mut Context<Self>) {
        let Some((session, tab)) = self.active_tab() else { return };
        let terminals = tab.panes.iter().filter(|p| !p.is_plugin && !p.is_suppressed).count();
        let (session, tab_id) = (session.to_string(), tab.id);
        if terminals <= 1 {
            self.request_close_tab(&session, tab_id, cx);
            return;
        }
        let pane = match &pane_id {
            Some(id) => tab.panes.iter().find(|p| p.qualified_id() == *id),
            None => tab.focused_pane(),
        };
        if let Some(pane) = pane.filter(|p| p.is_command()) {
            let reason = if pane.is_suspended() { palette::Reason::Suspended } else { palette::Reason::Command };
            let target = palette::CloseTarget::Pane { session: session.clone(), tab_id, pane_id: pane.qualified_id() };
            let tabs = vec![(tab_id, pane.title.clone(), reason)];
            self.context_menu = None;
            self.palette = Some(Palette::close_confirm(session, target, tabs));
            cx.notify();
            return;
        }
        self.close_pane_now(&session, pane_id, cx);
    }

    fn close_pane_now(&mut self, session: &str, pane_id: Option<String>, cx: &mut Context<Self>) {
        self.freeze(cx);
        let mut args = vec!["close-pane".to_string()];
        args.extend(pane_id.map(|id| ["--pane-id".to_string(), id]).into_iter().flatten());
        self.run_action(session, args, cx);
    }

    /// Focus a pane in the active tab, marking it focused until the next
    /// poll confirms it.
    fn focus_pane(&mut self, pane_id: u64, cx: &mut Context<Self>) {
        let Some(session) = self.active.clone() else { return };
        let Some(tab) = self
            .sessions
            .iter_mut()
            .find(|s| s.name == session)
            .and_then(|s| s.tabs.iter_mut().find(|t| t.active))
        else {
            return;
        };
        let Some(pane) = tab.panes.iter().find(|p| p.id == pane_id && !p.is_plugin) else { return };
        if pane.is_focused {
            return;
        }
        let qualified = pane.qualified_id();
        for p in &mut tab.panes {
            if !p.is_floating {
                p.is_focused = p.id == pane_id && !p.is_plugin;
            }
        }
        cx.notify();
        self.run_action(&session, vec!["focus-pane-id".into(), qualified], cx);
    }

    /// The active tab's tiled panes, which box draws chrome around. While
    /// a pane is zoomed, the terminal panes it hides are left out.
    fn tiled_panes(&self) -> Vec<&zellij::Pane> {
        let Some((_, tab)) = self.active_tab() else { return vec![] };
        let bar = tab.bottom_bar().map(|p| p.id);
        let zoomed = tab.panes.iter().any(|p| p.is_fullscreen);
        tab.panes
            .iter()
            .filter(|p| !p.is_floating && !p.is_suppressed && p.pane_columns > 0 && p.pane_rows > 0)
            .filter(|p| !(p.is_plugin && Some(p.id) == bar))
            .filter(|p| !zoomed || p.is_fullscreen || p.is_plugin)
            .collect()
    }

    /// Whether the active tab's focused pane is zoomed to fill the tab.
    fn pane_zoomed(&self) -> bool {
        self.active_tab().and_then(|(_, t)| t.focused_pane()).is_some_and(|p| p.is_fullscreen)
    }

    /// Whether the active tab has more than one terminal pane to zoom
    /// between, counting the ones a zoom hides.
    fn can_zoom(&self) -> bool {
        self.active_tab().is_some_and(|(_, t)| t.panes.iter().filter(|p| !p.is_plugin && !p.is_floating && !p.is_suppressed).count() > 1)
    }

    /// Zoom a pane in the active tab (the focused one if `pane_id` is
    /// `None`) to fill the tab, or restore it if it's zoomed. Box lays the
    /// tab out itself straight away, so the boxes slide to their new
    /// places without waiting for zellij to be polled.
    fn toggle_zoom(&mut self, pane_id: Option<u64>, cx: &mut Context<Self>) {
        if !self.can_zoom() {
            return;
        }
        let Some(session) = self.active.clone() else { return };
        let Some(tab) = self
            .sessions
            .iter_mut()
            .find(|s| s.name == session)
            .and_then(|s| s.tabs.iter_mut().find(|t| t.active))
        else {
            return;
        };
        let key = (session.clone(), tab.id);
        let tiled = |p: &zellij::Pane| !p.is_plugin && !p.is_floating && !p.is_suppressed;
        let target = match pane_id {
            Some(id) => tab.panes.iter().find(|p| p.id == id && tiled(p)),
            None => tab.panes.iter().find(|p| p.is_focused && tiled(p)),
        };
        let Some(target) = target.map(|p| p.id) else { return };
        let mut actions = vec![];
        if let Some(p) = tab.panes.iter().find(|p| p.id == target && tiled(p) && !p.is_focused) {
            actions.push(vec!["focus-pane-id".to_string(), p.qualified_id()]);
        }
        actions.push(vec!["toggle-fullscreen".to_string()]);
        let zoomed = tab.panes.iter().any(|p| p.is_fullscreen);
        let predicted = if !zoomed {
            let panes = || tab.panes.iter().filter(|p| tiled(p));
            let (x, y) = (panes().map(|p| p.pane_x).min(), panes().map(|p| p.pane_y).min());
            let (right, bottom) =
                (panes().map(|p| p.pane_x + p.pane_columns).max(), panes().map(|p| p.pane_y + p.pane_rows).max());
            match (x, y, right, bottom) {
                (Some(x), Some(y), Some(right), Some(bottom)) if bottom > y + 1 => {
                    self.unzoomed.insert(key, tab.panes.clone());
                    for p in tab.panes.iter_mut().filter(|p| tiled(p)) {
                        p.is_focused = p.id == target;
                    }
                    let p = tab.panes.iter_mut().find(|p| p.id == target && tiled(p)).expect("target is tiled");
                    p.is_fullscreen = true;
                    (p.pane_x, p.pane_y, p.pane_columns, p.pane_rows) = (x, y, right - x, bottom - y);
                    // Zellij keeps the frame's title row and drops the
                    // divider, as the pane no longer has a neighbour.
                    (p.pane_content_x, p.pane_content_y, p.pane_content_columns, p.pane_content_rows) =
                        (x, y + 1, right - x, bottom - y - 1);
                    true
                }
                _ => false,
            }
        } else if let Some(before) = self.unzoomed.remove(&key) {
            for p in &mut tab.panes {
                if let Some(old) = before.iter().find(|o| o.id == p.id && o.is_plugin == p.is_plugin) {
                    (p.pane_x, p.pane_y, p.pane_columns, p.pane_rows) = (old.pane_x, old.pane_y, old.pane_columns, old.pane_rows);
                    (p.pane_content_x, p.pane_content_y, p.pane_content_columns, p.pane_content_rows) =
                        (old.pane_content_x, old.pane_content_y, old.pane_content_columns, old.pane_content_rows);
                }
                p.is_fullscreen = false;
            }
            true
        } else {
            false
        };
        if predicted {
            // Drop session lists fetched before the zoom, which would undo it.
            self.edits += 1;
            cx.notify();
        } else {
            self.freeze(cx);
        }
        self.run_actions(&session, actions, cx);
    }

    /// Rows the active tab's bottom bar takes. They're added below the
    /// visible grid, so zellij lays the bar out out of sight.
    fn hidden_rows(&self) -> usize {
        self.active_tab().and_then(|(_, tab)| tab.bottom_bar()).map_or(0, |p| p.pane_rows)
    }

    /// Whether the active tab's panes have frames for box's chrome to
    /// replace.
    fn has_pane_frames(&self) -> bool {
        self.tiled_panes().iter().any(|p| p.has_frame())
    }

    /// Each tiled pane with its level: how many panes are stacked above it.
    /// Every title gets `title_extra` more height than the one grid row
    /// zellij gives it, so a pane's content is pushed down by that much
    /// for its own title and each title above it.
    fn pane_levels(&self) -> Vec<(&zellij::Pane, usize)> {
        let mut panes = self.tiled_panes();
        panes.sort_by_key(|p| p.pane_y);
        let mut levels: Vec<(&zellij::Pane, usize)> = vec![];
        for pane in panes {
            let level = levels
                .iter()
                .filter(|(above, _)| {
                    above.pane_y + above.pane_rows <= pane.pane_y
                        && above.pane_x < pane.pane_x + pane.pane_columns
                        && pane.pane_x < above.pane_x + above.pane_columns
                })
                .map(|(_, level)| level + 1)
                .max()
                .unwrap_or(0);
            levels.push((pane, level));
        }
        levels
    }

    /// Height each pane title gets beyond its grid row, plus the gap
    /// between title and content.
    fn title_extra(&self) -> Pixels {
        let lh = self.term_geometry.get().map_or(px(16.0), |g| g.line_height);
        (px(PANE_TITLE_HEIGHT + PANE_TITLE_GAP) - lh).max(px(0.0))
    }

    /// Height kept free of grid rows for the deepest stack of titles.
    fn reserved_height(&self) -> Pixels {
        let deepest = self.pane_levels().iter().map(|(_, level)| level + 1).max().unwrap_or(0);
        self.title_extra() * deepest as f32
    }

    /// Grid areas to paint and where, or `None` to paint the whole grid.
    /// Frames are themed invisible, so painting them while the layout is
    /// pending doesn't show.
    fn pane_regions(&self) -> Option<Vec<terminal_view::Region>> {
        if self.layout_pending || !self.has_pane_frames() {
            return None;
        }
        let extra = self.title_extra();
        Some(
            self.pane_levels()
                .into_iter()
                .map(|(p, level)| terminal_view::Region {
                    rect: terminal_view::CellRect {
                        x: p.pane_content_x,
                        y: p.pane_content_y,
                        cols: p.pane_content_columns,
                        rows: p.pane_content_rows,
                    },
                    offset_x: px(0.0),
                    offset_y: extra * (level + 1) as f32,
                    clip: None,
                    dim: self.pane_dim(p.is_focused),
                })
                .collect(),
        )
    }

    /// How much to darken unfocused panes: only in tabs with several
    /// terminal panes.
    fn unfocused_dim(&self) -> f32 {
        let terminals = self.tiled_panes().iter().filter(|p| !p.is_plugin).count();
        if terminals > 1 { crate::config::theme().unfocused_pane_dim } else { 0.0 }
    }

    /// How much to darken every pane while the palette is open over them.
    fn overlay_dim(&self) -> f32 {
        crate::config::theme().overlay_pane_dim * self.palette_openness()
    }

    /// How much to darken a pane: every pane while the palette is open,
    /// otherwise unfocused ones in tabs with several terminal panes.
    fn pane_dim(&self, focused: bool) -> f32 {
        let resting = if focused { 0.0 } else { self.unfocused_dim() };
        resting + (crate::config::theme().overlay_pane_dim - resting) * self.palette_openness()
    }

    /// Each framed pane's box, relative to the grid's origin. Boxes reach
    /// halfway into the divider zellij puts between panes (or the window
    /// padding at the grid's edges), short of a small gap.
    fn pane_box_targets(&self, cw: Pixels, lh: Pixels) -> HashMap<u64, Bounds<Pixels>> {
        let extra = self.title_extra();
        let grid_rows = self.term_geometry.get().map_or(0, |g| g.rows);
        let grid_bottom = lh * grid_rows as f32 + self.reserved_height();
        let margin_x = cw / 2.0 - px(PANE_GAP / 2.0);
        let margin_y = lh / 2.0 - px(PANE_GAP / 2.0);
        self.pane_levels()
            .into_iter()
            .filter(|(p, _)| p.has_frame())
            .map(|(pane, level)| {
                let left = cw * pane.pane_content_x as f32 - margin_x;
                let right = cw * (pane.pane_content_x + pane.pane_content_columns) as f32 + margin_x;
                let top = lh * pane.pane_y as f32 + extra * level as f32;
                // Panes along the bottom stretch to it: columns with fewer
                // titles stacked in them leave spare height there.
                let bottom = if pane.pane_y + pane.pane_rows >= grid_rows {
                    grid_bottom + margin_y
                } else {
                    lh * (pane.pane_content_y + pane.pane_content_rows) as f32 + extra * (level + 1) as f32 + margin_y
                };
                (pane.id, Bounds::new(point(left, top), size(right - left, bottom - top)))
            })
            .collect()
    }

    /// Take the active tab's pane boxes, starting a slide if panes were
    /// created or closed.
    fn update_pane_boxes(&mut self, window: &mut Window) {
        let Some(tab) = self.active_tab().map(|(s, t)| (s.to_string(), t.id)) else { return };
        let (cw, lh) = terminal_view::cell_size(window, self.font_size());
        let targets = self.pane_box_targets(cw, lh);
        // Once a dropped divider's resize has landed, slide from where the
        // boxes were dropped rather than jumping back first.
        if self.frozen.is_none() && self.pane_drag.as_ref().is_some_and(|d| d.released) {
            let from = targets.keys().filter_map(|&id| Some((id, self.pane_box(id)?))).collect();
            self.pane_drag = None;
            self.pane_boxes.update(tab, targets);
            self.pane_boxes.slide = Some((Instant::now(), from));
        } else {
            self.pane_boxes.update(tab, targets);
        }
        if self.pane_boxes.progress().is_some() {
            window.request_animation_frame();
        }
    }

    /// `pane_regions`, moved along with their boxes while they slide and
    /// clipped to them.
    fn painted_regions(&self) -> Option<Vec<terminal_view::Region>> {
        let mut regions = self.pane_regions()?;
        let sliding = self.pane_boxes.progress().is_some();
        if !sliding && self.pane_drag.is_none() {
            return Some(regions);
        }
        let ids = self.pane_levels().into_iter().map(|(p, _)| p.id);
        for (region, id) in regions.iter_mut().zip(ids) {
            let (Some(now), Some(target)) = (self.pane_box(id), self.pane_boxes.targets.get(&id)) else {
                continue;
            };
            if sliding {
                region.offset_x += now.origin.x - target.origin.x;
                region.offset_y += now.origin.y - target.origin.y;
            }
            region.clip = Some(now);
        }
        Some(regions)
    }

    /// Where a pane's box is drawn now, following a divider drag.
    fn pane_box(&self, id: u64) -> Option<Bounds<Pixels>> {
        let mut b = self.pane_boxes.current(id)?;
        let Some(drag) = &self.pane_drag else { return Some(b) };
        let d = drag.delta;
        let (before, after) = (drag.edge.before.contains(&id), drag.edge.after.contains(&id));
        match drag.edge.axis {
            EdgeAxis::Vertical if before => b.size.width += d,
            EdgeAxis::Vertical if after => {
                b.origin.x += d;
                b.size.width -= d;
            }
            EdgeAxis::Horizontal if before => b.size.height += d,
            EdgeAxis::Horizontal if after => {
                b.origin.y += d;
                b.size.height -= d;
            }
            _ => {}
        }
        Some(b)
    }

    /// The dividers between the active tab's framed panes.
    fn pane_edges(&self) -> Vec<PaneEdge> {
        let panes: Vec<&zellij::Pane> = self.tiled_panes().into_iter().filter(|p| p.has_frame()).collect();
        let targets = &self.pane_boxes.targets;
        let mut edges: Vec<PaneEdge> = vec![];
        for axis in [EdgeAxis::Vertical, EdgeAxis::Horizontal] {
            // (start, end) along the drag axis and across it, in cells.
            let along = |p: &zellij::Pane| match axis {
                EdgeAxis::Vertical => (p.pane_x, p.pane_x + p.pane_columns),
                EdgeAxis::Horizontal => (p.pane_y, p.pane_y + p.pane_rows),
            };
            let across = |p: &zellij::Pane| match axis {
                EdgeAxis::Vertical => (p.pane_y, p.pane_y + p.pane_rows),
                EdgeAxis::Horizontal => (p.pane_x, p.pane_x + p.pane_columns),
            };
            for a in &panes {
                for b in &panes {
                    let cell = along(a).1;
                    if along(b).0 != cell {
                        continue;
                    }
                    let (a0, a1) = across(a);
                    let (b0, b1) = across(b);
                    if a0 >= b1 || b0 >= a1 {
                        continue;
                    }
                    // Grow the edge to every pane on either side that
                    // overlaps it: zellij moves them together.
                    let (mut lo, mut hi) = (a0.min(b0), a1.max(b1));
                    let (mut before, mut after) = (vec![a.id], vec![b.id]);
                    loop {
                        let mut grew = false;
                        for p in &panes {
                            let (p0, p1) = across(p);
                            if p0 >= hi || lo >= p1 {
                                continue;
                            }
                            let side = if along(p).1 == cell {
                                &mut before
                            } else if along(p).0 == cell {
                                &mut after
                            } else {
                                continue;
                            };
                            if !side.contains(&p.id) {
                                side.push(p.id);
                                (lo, hi) = (lo.min(p0), hi.max(p1));
                                grew = true;
                            }
                        }
                        if !grew {
                            break;
                        }
                    }
                    before.sort();
                    after.sort();
                    if edges.iter().any(|e| e.axis == axis && e.cell == cell && e.before == before) {
                        continue;
                    }
                    let boxes = |ids: &[u64]| ids.iter().filter_map(|id| targets.get(id)).copied().collect::<Vec<_>>();
                    let (bb, ab) = (boxes(&before), boxes(&after));
                    if bb.is_empty() || ab.is_empty() {
                        continue;
                    }
                    let all = bb.iter().chain(&ab);
                    let handle = match axis {
                        EdgeAxis::Vertical => {
                            let end = bb.iter().map(|b| b.origin.x + b.size.width).fold(px(f32::MIN), Pixels::max);
                            let start = ab.iter().map(|b| b.origin.x).fold(px(f32::MAX), Pixels::min);
                            let top = all.clone().map(|b| b.origin.y).fold(px(f32::MAX), Pixels::min);
                            let bottom = all.map(|b| b.origin.y + b.size.height).fold(px(f32::MIN), Pixels::max);
                            let mid = (end + start) / 2.0;
                            Bounds::new(point(mid - px(PANE_HANDLE / 2.0), top), size(px(PANE_HANDLE), bottom - top))
                        }
                        EdgeAxis::Horizontal => {
                            let end = bb.iter().map(|b| b.origin.y + b.size.height).fold(px(f32::MIN), Pixels::max);
                            let start = ab.iter().map(|b| b.origin.y).fold(px(f32::MAX), Pixels::min);
                            let left = all.clone().map(|b| b.origin.x).fold(px(f32::MAX), Pixels::min);
                            let right = all.map(|b| b.origin.x + b.size.width).fold(px(f32::MIN), Pixels::max);
                            let mid = (end + start) / 2.0;
                            Bounds::new(point(left, mid - px(PANE_HANDLE / 2.0)), size(right - left, px(PANE_HANDLE)))
                        }
                    };
                    edges.push(PaneEdge { axis, cell, before, after, handle });
                }
            }
        }
        edges
    }

    /// Start dragging a divider. The frame freezes until zellij has
    /// resized the panes after the drag.
    fn start_pane_drag(&mut self, edge: PaneEdge, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((session, _)) = self.active_tab() else { return };
        let session = session.to_string();
        let Some(g) = self.term_geometry.get() else { return };
        let (min_w, min_h) = (g.cell_width * PANE_MIN_COLUMNS, px(PANE_TITLE_HEIGHT) + g.line_height * PANE_MIN_ROWS);
        let extent = |ids: &[u64]| {
            ids.iter()
                .filter_map(|id| self.pane_boxes.targets.get(id))
                .map(|b| match edge.axis {
                    EdgeAxis::Vertical => b.size.width - min_w,
                    EdgeAxis::Horizontal => b.size.height - min_h,
                })
                .fold(px(f32::MAX), Pixels::min)
                .max(px(0.0))
        };
        let (min_delta, max_delta) = (-extent(&edge.before), extent(&edge.after));
        let start = match edge.axis {
            EdgeAxis::Vertical => position.x,
            EdgeAxis::Horizontal => position.y,
        };
        self.freeze(cx);
        self.pane_drag = Some(PaneDrag { session, edge, start, delta: px(0.0), min_delta, max_delta, released: false });
        cx.notify();
    }

    fn drag_pane_edge(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.pane_drag.as_mut().filter(|d| !d.released) else { return };
        let at = match drag.edge.axis {
            EdgeAxis::Vertical => position.x,
            EdgeAxis::Horizontal => position.y,
        };
        drag.delta = (at - drag.start).clamp(drag.min_delta, drag.max_delta);
        cx.notify();
    }

    /// Finish a divider drag: resize in zellij, keeping the frame frozen
    /// until it has settled.
    fn drop_pane_edge(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.pane_drag.as_mut().filter(|d| !d.released) else { return };
        drag.released = true;
        let Some(g) = self.term_geometry.get() else { return };
        let drag = self.pane_drag.as_ref().unwrap();
        let step = match drag.edge.axis {
            EdgeAxis::Vertical => g.cell_width,
            EdgeAxis::Horizontal => g.line_height,
        };
        let cells = (drag.delta / step).round() as isize;
        let pane = self
            .tiled_panes()
            .into_iter()
            .find(|p| drag.edge.before.first() == Some(&p.id))
            .map(|p| (p.id, p.is_plugin, p.qualified_id()));
        let Some(pane) = pane.filter(|_| cells != 0) else {
            self.cancel_pane_drag(cx);
            return;
        };
        let target = (drag.edge.cell as isize + cells).max(0) as usize;
        let (session, axis) = (drag.session.clone(), drag.edge.axis);
        self.dispatch(Action::ResizePane { session, pane, axis, target }, cx);
    }

    /// Move the divider after `pane` along `axis` to cell `target`.
    fn resize_pane(&mut self, session: String, pane: (u64, bool, String), axis: EdgeAxis, target: usize, cx: &mut Context<Self>) {
        // A fresh freeze for the resize, so a session list fetched during
        // the drag isn't taken for the result.
        self.freeze(cx);
        if let Some(frozen) = &mut self.frozen {
            frozen.since = Instant::now();
        }
        let freeze = self.frozen.as_ref().map(|f| f.id);
        let started = self.edits;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    resize_edge(&session, pane, axis, target)?;
                    zellij::refresh_sessions()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.layout_pending = false;
                this.settle(freeze, result, started, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_pane_drag(&mut self, cx: &mut Context<Self>) {
        if self.pane_drag.take().is_some() {
            self.thaw(cx);
        }
    }

    /// End a freeze that didn't change the layout.
    fn thaw(&mut self, cx: &mut Context<Self>) {
        if let Some(Frozen { sessions: Some((result, started)), .. }) = self.frozen.take() {
            self.apply_sessions(result, started, cx);
        }
        cx.notify();
    }

    /// The grid cell under a window position, following pane offsets.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let g = self.term_geometry.get()?;
        let regions = self.pane_regions().unwrap_or_default();
        let Some(region) = terminal_view::region_at(&regions, g.origin, g.cell_width, g.line_height, position) else {
            return Some(g.cell_at(position));
        };
        let r = region.rect;
        let x = ((position.x - g.origin.x) / g.cell_width).floor().max(0.0) as usize;
        let y = ((position.y - g.origin.y - region.offset_y) / g.line_height).floor().max(0.0) as usize;
        Some((x.clamp(r.x, r.x + r.cols.max(1) - 1), y.clamp(r.y, r.y + r.rows.max(1) - 1)))
    }

    /// The tiled terminal pane under a window position, unless it's
    /// already focused.
    fn unfocused_pane_at(&self, position: Point<Pixels>) -> Option<u64> {
        let (col, row) = self.cell_at(position)?;
        self.tiled_panes()
            .into_iter()
            .find(|p| {
                !p.is_plugin
                    && (p.pane_x..p.pane_x + p.pane_columns).contains(&col)
                    && (p.pane_y..p.pane_y + p.pane_rows).contains(&row)
            })
            .filter(|p| !p.is_focused)
            .map(|p| p.id)
    }

    /// The URL at a window position in the active terminal, if any.
    fn link_at(&self, position: Point<Pixels>) -> Option<links::Link> {
        let g = self.term_geometry.get()?;
        let term = self.active_terminal()?;
        let (col, row) = self.cell_at(position)?;
        let regions = self.pane_regions().unwrap_or_default();
        let rect = match terminal_view::region_at(&regions, g.origin, g.cell_width, g.line_height, position) {
            Some(r) if r.bounds(g.origin, g.cell_width, g.line_height).contains(&position) => r.rect,
            Some(_) => return None,
            None => terminal_view::CellRect { x: 0, y: 0, cols: g.cols, rows: g.rows },
        };
        let whole = Bounds::new(g.origin, gpui::size(g.cell_width * g.cols as f32, g.line_height * g.rows as f32));
        if regions.is_empty() && !whole.contains(&position) {
            return None;
        }
        let mut link = links::link_at(&term.snapshot(), rect, col, row)?;
        if let links::Target::Path { path, line } = &link.target {
            let (_, tab) = self.active_tab()?;
            let pane = tab
                .panes
                .iter()
                .find(|p| !p.is_plugin && p.pane_content_x == rect.x && p.pane_content_y == rect.y)
                .or_else(|| tab.focused_pane())?;
            let path = existing_file_in(pane.pane_cwd.as_deref()?, path)?;
            link.target = links::Target::Path { path, line: *line };
        }
        Some(link)
    }

    /// Open a file in $EDITOR in a new tab, at a line if one's given.
    fn open_in_editor(&mut self, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        let Some((session, _)) = self.active_tab() else { return };
        let session = session.to_string();
        let cwd = self.focused_cwd(&session);
        cx.spawn(async move |this, cx| {
            let editor = cx.background_executor().spawn(async { env::editor() }).await;
            let _ = this.update(cx, |this, cx| {
                let mut args = vec!["new-tab".to_string(), "--close-on-exit".into()];
                if let Some(cwd) = cwd {
                    args.extend(["--cwd".into(), cwd]);
                }
                // sh splits $EDITOR into words, so "code -w" works too.
                args.extend(["--".into(), "/bin/sh".into(), "-c".into(), format!("exec {editor} \"$@\""), "sh".into()]);
                if let Some(line) = line {
                    args.push(format!("+{line}"));
                }
                args.push(path);
                this.run_action(&session, args, cx);
            });
        })
        .detach();
    }

    /// Track the link under the mouse while Cmd is held.
    fn update_hovered_link(&mut self, position: Point<Pixels>, modifiers: &Modifiers, cx: &mut Context<Self>) {
        let link = if modifiers.platform && self.mouse_button.is_none() { self.link_at(position) } else { None };
        if link != self.hovered_link {
            self.hovered_link = link;
            self.terminal_pane.update(cx, |_, cx| cx.notify());
        }
    }

    /// Hold the current frame on screen until the layout change about to
    /// be made has settled. A change made while frozen extends the freeze.
    fn freeze(&mut self, cx: &mut Context<Self>) {
        self.freezes += 1;
        let id = self.freezes;
        if let Some(frozen) = &mut self.frozen {
            frozen.id = id;
            frozen.sessions = None;
            return;
        }
        let Some(term) = self.active_terminal() else { return };
        self.frozen = Some(Frozen { id, snapshot: Arc::new(term.snapshot()), since: Instant::now(), sessions: None });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let Ok(done) = this.update(cx, |this, cx| {
                    let Some(frozen) = &this.frozen else { return true };
                    if this.pane_drag.as_ref().is_some_and(|d| !d.released) {
                        return false;
                    }
                    let settled = frozen.sessions.is_some() && this.last_output.elapsed() >= LAYOUT_SETTLE;
                    if settled || frozen.since.elapsed() >= LAYOUT_FREEZE_MAX {
                        this.unfreeze(cx);
                        return true;
                    }
                    false
                }) else {
                    break;
                };
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    /// Show the live terminal again, with the session list fetched after
    /// the change. If it hasn't arrived, chrome waits for it.
    fn unfreeze(&mut self, cx: &mut Context<Self>) {
        let Some(frozen) = self.frozen.take() else { return };
        self.last_unfreeze = Some(Instant::now());
        match frozen.sessions {
            Some((result, started)) => self.apply_sessions(result, started, cx),
            None => {
                self.layout_pending = true;
                cx.notify();
            }
        }
    }

    /// Apply a session list fetched after a layout change, or keep it
    /// until the freeze it belongs to ends.
    fn settle(&mut self, freeze: Option<u64>, result: anyhow::Result<Vec<Session>>, started: u64, cx: &mut Context<Self>) {
        match &mut self.frozen {
            Some(frozen) if Some(frozen.id) == freeze => frozen.sessions = Some((result, started)),
            Some(_) => {}
            None => self.apply_sessions(result, started, cx),
        }
    }

    /// Pane positions only arrive with the session poll, so fetch them
    /// again shortly after the grid changes size rather than waiting.
    fn refresh_after_resize(&mut self, cx: &mut Context<Self>) {
        let size = self.term_geometry.get().map(|g| (g.cols, g.rows + self.hidden_rows()));
        if size == self.grid_size || self.refresh_pending {
            return;
        }
        let follow_up = self.frozen.is_some() || self.last_unfreeze.is_some_and(|t| t.elapsed() < LAYOUT_FOLLOW_UP);
        if follow_up {
            self.freeze(cx);
        } else if self.grid_size.is_some() {
            self.layout_pending = true;
        }
        let freeze = self.frozen.as_ref().map(|f| f.id);
        self.grid_size = size;
        self.refresh_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESIZE_REFRESH_DELAY).await;
            let Ok(started) = this.read_with(cx, |this, _| this.edits) else { return };
            let result = cx.background_executor().spawn(async { zellij::refresh_sessions() }).await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_pending = false;
                this.layout_pending = false;
                this.settle(freeze, result, started, cx);
                this.refresh_after_resize(cx);
            });
        })
        .detach();
    }

    /// Act on requests from the programs in every attached terminal.
    fn handle_ui_events(&mut self, cx: &mut Context<Self>) {
        let active = self.active.clone();
        for (session, term) in &self.terminals {
            let visible = active.as_ref() == Some(session);
            for event in term.take_ui_events() {
                match event {
                    UiEvent::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                    // Only the visible session's client names the window.
                    UiEvent::Title(title) if visible => self.title = title,
                    UiEvent::Title(_) => {}
                    UiEvent::Bell if visible => bell(),
                    UiEvent::Bell => {}
                }
            }
        }
    }

    /// The active session's client has exited (e.g. its last tab was
    /// closed): forget it and move to the next live session.
    fn handle_exited_client(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else { return };
        if !self.terminals.get(&name).is_some_and(|t| t.has_exited()) {
            return;
        }
        self.terminals.remove(&name);
        self.pending_sessions.remove(&name);
        self.edits += 1;
        let pos = self.sessions.iter().position(|s| s.name == name).unwrap_or(0);
        self.sessions.retain(|s| s.name != name);
        self.active = None;
        let next = self.sessions[pos.min(self.sessions.len())..]
            .iter()
            .chain(self.sessions.iter())
            .next()
            .map(|s| s.name.clone());
        if let Some(next) = next {
            self.activate(&next, cx);
        }
        // Zellij keeps a session whose last tab closed as resurrectable;
        // closing it in box should get rid of it.
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { zellij::delete_if_exited(&name) }).await;
            if let Err(e) = result {
                let _ = this.update(cx, |this, cx| this.show_error(e.to_string(), cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn new_tab(&mut self, session: &str, cx: &mut Context<Self>) {
        self.collapsed.remove(session);
        self.activate(session, cx);
        let cwd = self.focused_cwd(session);
        self.new_tabs.entry(session.to_string()).or_default().push_back(cwd);
        if self.opening_tabs.insert(session.to_string()) {
            self.open_queued_tabs(session.to_string(), cx);
        }
    }

    /// Open a session's queued tabs one after another, then refresh the
    /// sidebar once they're all open.
    fn open_queued_tabs(&mut self, session: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                // Stop in the same update that finds the queue empty, so a
                // ⌘T after it starts a new task rather than being missed.
                let next = this.update(cx, |this, _| match this.new_tabs.get_mut(&session).and_then(VecDeque::pop_front) {
                    Some(cwd) => Ok(cwd),
                    None => {
                        this.new_tabs.remove(&session);
                        this.opening_tabs.remove(&session);
                        Err((this.edits, this.frozen.as_ref().map(|f| f.id)))
                    }
                });
                let Ok(next) = next else { return };
                let cwd = match next {
                    Ok(cwd) => cwd,
                    Err((started, freeze)) => {
                        let result = cx.background_executor().spawn(async { zellij::refresh_sessions() }).await;
                        let _ = this.update(cx, |this, cx| {
                            this.layout_pending = false;
                            this.settle(freeze, result, started, cx);
                        });
                        return;
                    }
                };
                let name = session.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let mut args = vec!["new-tab"];
                        if let Some(cwd) = &cwd {
                            args.extend(["--cwd", cwd]);
                        }
                        zellij::action(&name, &args)
                    })
                    .await;
                // Zellij gives up waiting on a busy server after a second
                // but usually still opens the tab.
                if let Err(e) = result
                    && !format!("{e:#}").contains("outcome is unknown")
                {
                    let _ = this.update(cx, |this, cx| this.show_error(format!("Couldn't open a tab: {e}"), cx));
                }
            }
        })
        .detach();
    }

    fn find_tab(&self, session: &str, tab_id: u64) -> Option<&zellij::Tab> {
        self.sessions.iter().find(|s| s.name == session)?.tabs.iter().find(|t| t.id == tab_id)
    }

    /// Whether the tab's project starts it suspended, like a dev server
    /// run on demand. Only these get a suspend button and a close prompt.
    fn is_suspendable(&self, session: &str, tab: &zellij::Tab) -> bool {
        tab.is_launcher() && self.start_suspended.get(session).is_some_and(|tabs| tabs.contains(&tab.name))
    }

    /// Closes the tab, or asks first if its project starts it suspended,
    /// since those are easy to lose by accident.
    fn request_close_tab(&mut self, session: &str, tab_id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.find_tab(session, tab_id).filter(|t| self.is_suspendable(session, t)) else {
            self.close_tab(session, tab_id, cx);
            return;
        };
        let reason = if tab.is_suspended() { palette::Reason::Suspended } else { palette::Reason::Command };
        let name = tab_presentation(tab).name.to_string();
        let target = palette::CloseTarget::Tab { session: session.to_string(), tab_id, name: name.clone() };
        self.context_menu = None;
        self.palette = Some(Palette::close_confirm(session.to_string(), target, vec![(tab_id, name, reason)]));
        cx.notify();
    }

    /// Runs the tab's held command panes, or interrupts its running ones
    /// so zellij holds them again.
    fn toggle_suspended(&mut self, session: &str, tab_id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.find_tab(session, tab_id) else { return };
        let actions = if tab.is_suspended() { tab.resume_actions() } else { tab.suspend_actions() };
        if !actions.is_empty() {
            self.run_actions(session, actions, cx);
        }
    }

    fn close_tab(&mut self, session: &str, tab_id: u64, cx: &mut Context<Self>) {
        self.edits += 1;
        self.closing.insert((session.to_string(), tab_id), Instant::now());
        let mut actions = Vec::new();
        if let Some(s) = self.sessions.iter_mut().find(|s| s.name == session) {
            // Zellij falls back to the first tab when the active one closes,
            // since go-to-tab-by-id leaves no tab history, so move to a
            // neighbour first.
            if let Some(i) = s.tabs.iter().position(|t| t.id == tab_id && t.active) {
                let next = s.tabs.get(i + 1).or_else(|| i.checked_sub(1).and_then(|j| s.tabs.get(j)));
                if let Some(next) = next.map(|t| t.id) {
                    for tab in &mut s.tabs {
                        tab.active = tab.id == next;
                    }
                    actions.push(vec!["go-to-tab-by-id".into(), next.to_string()]);
                }
            }
            s.tabs.retain(|t| t.id != tab_id);
        }
        cx.notify();
        actions.push(vec!["close-tab-by-id".into(), tab_id.to_string()]);
        self.run_actions(session, actions, cx);
    }

    fn any_visible_busy(&self) -> bool {
        self.sessions
            .iter()
            .filter(|s| !self.collapsed.contains(&s.name))
            .any(|s| s.tabs.iter().any(|t| t.is_busy()))
    }

    /// The focused pane's text, keyed by which pane it is and where.
    fn focused_screen(&self) -> Option<((String, usize, usize, usize, usize), terminal::announce::Screen)> {
        let (session, tab) = self.active_tab()?;
        let pane = tab.focused_pane().filter(|p| !p.is_plugin)?;
        let term = self.active_terminal()?;
        let (x, y, cols, rows) = (pane.pane_content_x, pane.pane_content_y, pane.pane_content_columns, pane.pane_content_rows);
        let screen = term.snapshot().screen(x, y, cols, rows, term.cursor_position().0);
        let key = format!("{session}/{}/{}/{cols}", tab.id, pane.id);
        Some(((key, x, y, rows, tab.panes.len()), screen))
    }

    /// Gives VoiceOver the cursor line once typing pauses. Each change
    /// interrupts VoiceOver's last echo, so one per keystroke leaves only
    /// the last character heard; a burst like `pwd` goes as one change.
    fn queue_cursor_line(&mut self, line: Option<(String, usize)>, cx: &mut Context<Self>) {
        if self.pending_cursor_line.as_ref() == Some(&line) {
            return;
        }
        let now = Instant::now();
        let since = *self.cursor_line_since.get_or_insert(now);
        self.pending_cursor_line = Some(line);
        let due = (now + Duration::from_millis(100)).min(since + Duration::from_millis(400));
        self.cursor_line_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(due.saturating_duration_since(Instant::now())).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(line) = this.pending_cursor_line.take() {
                    this.cursor_line = line;
                    this.cursor_line_since = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Notes new output for VoiceOver to read once it settles.
    fn observe_output(&mut self, cx: &mut Context<Self>) {
        if !announce::voice_over_enabled() {
            self.announcer.reset();
            self.cursor_line = None;
            self.pending_cursor_line = None;
            return;
        }
        // The program describes itself, so its cells aren't read out.
        if self.focused_program().is_some_and(|p| p.replaces_cells()) {
            self.announcer.reset();
            self.announce_task = None;
            self.cursor_line = None;
            self.pending_cursor_line = None;
            return;
        }
        let Some((key, screen)) = self.focused_screen() else {
            self.announcer.reset();
            self.cursor_line = None;
            self.pending_cursor_line = None;
            return;
        };
        let cursor_line = screen.cursor_row.and_then(|row| {
            let col = self.active_terminal()?.cursor_position().1.checked_sub(key.1)?;
            Some(announce::cursor_line(&screen.lines[row], col))
        });
        if cursor_line != self.cursor_line {
            self.queue_cursor_line(cursor_line, cx);
        }
        if !self.announce_output {
            self.announcer.reset();
            return;
        }
        let due = self.announcer.due();
        self.announcer.observe(key, screen, Instant::now());
        if self.announcer.due() != due {
            self.schedule_announcement(cx);
        }
    }

    fn schedule_announcement(&mut self, cx: &mut Context<Self>) {
        let Some(due) = self.announcer.due() else {
            self.announce_task = None;
            return;
        };
        self.announce_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(due.saturating_duration_since(Instant::now())).await;
            let _ = this.update(cx, |this, cx| {
                let Some((_, screen)) = this.focused_screen() else { return };
                let now = Instant::now();
                if this.announcer.due().is_some_and(|d| now >= d) {
                    if let Some(text) = this.announcer.take(screen, now) {
                        this.speak(&text, cx);
                    }
                }
                this.schedule_announcement(cx);
            });
        }));
    }

    /// Has VoiceOver read `text` out, through the live region or directly.
    fn speak(&mut self, text: &str, cx: &mut Context<Self>) {
        match self.announce_via {
            announce::Via::Live => {
                self.live_output = announce::next_live_value(&self.live_output, text);
                zellij::debug::event("announce", None, format!("live {:?}", self.live_output));
                cx.notify();
            }
            announce::Via::Direct => {
                zellij::debug::event("announce", None, format!("direct {text:?}"));
                announce::announce(text);
            }
        }
    }

    /// `speak`, after the palette has closed, so VoiceOver doesn't cut it
    /// short to read where focus went.
    fn speak_later(&mut self, text: &'static str, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let _ = this.update(cx, |this, cx| this.speak(text, cx));
        })
        .detach();
    }

    fn active_terminal(&self) -> Option<&Arc<Terminal>> {
        self.terminals.get(self.active.as_ref()?)
    }

    fn activate(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.creating.contains(name) {
            return;
        }
        let was_debug = self.debug_tab.take().is_some();
        let dead = self.terminals.get(name).is_some_and(|t| t.has_exited());
        if dead || !self.terminals.contains_key(name) {
            let project = self.pending_projects.remove(name);
            let argv = match zellij::attach_command(name, project.as_deref()) {
                Ok(argv) => argv,
                Err(e) => {
                    self.show_error(format!("attach {name}: {e}"), cx);
                    self.pending_sessions.remove(name);
                    return;
                }
            };
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..]);
            cmd.env("TERM", "xterm-256color");
            cmd.env("COLORTERM", "truecolor");
            cmd.env("TERM_PROGRAM", "box");
            cmd.env_remove("ZELLIJ");
            cmd.env_remove("ZELLIJ_SESSION_NAME");
            if let Some(home) = std::env::var_os("HOME") {
                cmd.cwd(home);
            }
            // Start at the size the grid is shown at, so zellij's first
            // frame isn't drawn for 80×24 and then redrawn.
            let (cols, rows) = self.term_geometry.get().map_or((80, 24), |g| (g.cols, g.rows));
            let command = argv.join(" ");
            match Terminal::spawn_with_wake(cmd, cols, rows, self.wake.clone()) {
                Ok(t) => {
                    zellij::debug::event("zellij-cmd", Some(name), &command);
                    self.terminals.insert(name.to_string(), Arc::new(t));
                }
                Err(e) => {
                    zellij::debug::event("zellij-cmd", Some(name), &format!("{command} — couldn't start: {e}"));
                    self.show_error(env::missing_zellij().unwrap_or_else(|| format!("attach {name}: {e}")), cx);
                    self.pending_sessions.remove(name);
                    return;
                }
            }
        }
        if self.active.as_deref() != Some(name) {
            // The terminal being hidden loses focus and the one being shown
            // gains it, for programs that track focus (mode 1004).
            if let Some(old) = self.active_terminal() {
                old.report_focus(false);
            }
            if let Some(new) = self.terminals.get(name) {
                new.report_focus(self.window_active);
            }
        } else if was_debug && let Some(term) = self.terminals.get(name) {
            term.report_focus(self.window_active);
        }
        self.active = Some(name.to_string());
        cx.notify();
    }

    fn select_tab(&mut self, session: &str, tab_id: u64, cx: &mut Context<Self>) {
        self.activate(session, cx);
        // Optimistically mark the tab active. Polls are ignored until the
        // switch has happened (see `apply_sessions`), so one that read the
        // session just before can't put the old tab back.
        self.edits += 1;
        self.tab_switches += 1;
        zellij::debug::count("tab-switch");
        self.switching.insert(session.to_string(), (tab_id, Instant::now()));
        if let Some(s) = self.sessions.iter_mut().find(|s| s.name == session) {
            for tab in &mut s.tabs {
                tab.active = tab.id == tab_id;
            }
        }
        self.update_seen();
        let session = session.to_string();
        cx.spawn(async move |this, cx| {
            let (switched, result) = cx
                .background_executor()
                .spawn(async move {
                    let switched = zellij::go_to_tab(&session, tab_id);
                    let shown = session.clone();
                    (switched, zellij::poll_sessions_where(move |name| name == shown))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.tab_switches -= 1;
                if let Err(e) = switched {
                    this.show_error(format!("Couldn't switch tabs: {e}"), cx);
                }
                // Show what zellij has now, whether or not the switch
                // worked, unless another switch is still on its way.
                this.edits += 1;
                if this.tab_switches == 0 {
                    let started = this.edits;
                    let result = result.map(|listing| {
                        this.note_poll(&listing);
                        listing.sessions
                    });
                    this.apply_sessions(result, started, cx);
                }
            });
        })
        .detach();
    }

    /// Move a tab from one index to another within its session.
    fn move_tab(&mut self, session: &str, tab_id: u64, to: usize, cx: &mut Context<Self>) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.name == session) else { return };
        let Some(from) = s.tabs.iter().position(|t| t.id == tab_id) else { return };
        let to = to.min(s.tabs.len() - 1);
        if from == to {
            return;
        }
        self.edits += 1;
        let tab = s.tabs.remove(from);
        s.tabs.insert(to, tab);
        cx.notify();
        self.run_actions(session, zellij::move_tab_actions(tab_id, from, to), cx);
    }

    /// A tab row's current vertical offset, part way through any slide.
    fn tab_shift(&self, key: &(String, u64)) -> f32 {
        let Some(&(from, to, start)) = self.tab_shifts.get(key) else { return 0.0 };
        let t = ease_out(start.elapsed().as_secs_f32() / TAB_SHIFT.as_secs_f32());
        from + (to - from) * t
    }

    fn tab_shifting(&self) -> bool {
        self.tab_shifts.values().any(|(_, _, start)| start.elapsed() < TAB_SHIFT)
    }

    /// How far a tab row is through entering, from 0.0 (hidden, off to the
    /// right) to 1.0 (in place).
    fn tab_entrance(&self, key: &(String, u64)) -> f32 {
        entrance_progress(self.tab_entrances.get(key).copied())
    }

    fn session_entrance(&self, name: &str) -> f32 {
        entrance_progress(self.session_entrances.get(name).copied())
    }

    /// Compare the sessions with those last drawn, leaving any session or
    /// tab that has gone behind to fade out where it was.
    fn note_departures(&mut self) {
        let now = Instant::now();
        self.departed_sessions.retain(|d| d.since.elapsed() < d.lifetime());
        self.departed_tabs.retain(|_, tabs| {
            tabs.retain(|d| d.since.elapsed() < d.lifetime());
            !tabs.is_empty()
        });
        if self.sessions == self.drawn_sessions {
            return;
        }
        let drawn = std::mem::replace(&mut self.drawn_sessions, self.sessions.clone());
        for (i, old) in drawn.into_iter().enumerate() {
            let Some(new) = self.sessions.iter().find(|s| s.name == old.name) else {
                self.departed_tabs.remove(&old.name);
                self.departed_sessions.push(Departed { index: i, item: old, since: now, height: None });
                continue;
            };
            if new.stale || new.skipped {
                continue;
            }
            for (j, tab) in old.tabs.into_iter().enumerate() {
                if !new.tabs.iter().any(|t| t.id == tab.id) {
                    let height = self.tab_bounds.borrow().get(&(old.name.clone(), tab.id)).map(|b| f32::from(b.size.height));
                    self.departed_tabs
                        .entry(old.name.clone())
                        .or_default()
                        .push(Departed { index: j, item: tab, since: now, height });
                }
            }
        }
        self.departed_sessions.retain(|d| !self.sessions.iter().any(|s| s.name == d.item.name));
        for s in &self.sessions {
            if let Some(tabs) = self.departed_tabs.get_mut(&s.name) {
                tabs.retain(|d| !s.tabs.iter().any(|t| t.id == d.item.id));
            }
        }
    }

    /// The focused tab's row, relative to the tab list, as last painted.
    fn painted_row(&self, key: &(String, u64)) -> Option<Bounds<Pixels>> {
        let b = *self.tab_bounds.borrow().get(key)?;
        let list = self.tab_list_bounds.get().origin;
        Some(Bounds::new(point(b.origin.x - list.x, b.origin.y - list.y), b.size))
    }

    /// Where the sliding focus highlight is drawn now, relative to the tab
    /// list, if it is sliding.
    fn focus_highlight(&self) -> Option<Bounds<Pixels>> {
        let (from, start) = self.focus_slide?;
        let to = self.painted_row(self.drawn_focus.as_ref()?)?;
        let t = start.elapsed().as_secs_f32() / FOCUS_SLIDE.as_secs_f32();
        Some(lerp_bounds(from, to, ease_out(t)))
    }

    /// Start the highlight sliding when the focused tab changes.
    fn note_focus(&mut self) {
        if self.focus_slide.is_some_and(|(_, start)| start.elapsed() >= FOCUS_SLIDE) {
            self.focus_slide = None;
        }
        let focus = match self.debug_tab {
            Some(tab) => Some((debug_view::SESSION.to_string(), tab.id())),
            None => self.active_tab().map(|(s, t)| (s.to_string(), t.id)),
        };
        if focus == self.drawn_focus {
            return;
        }
        let from = self.focus_highlight().or_else(|| self.painted_row(self.drawn_focus.as_ref()?));
        let to = focus.as_ref().and_then(|f| self.painted_row(f));
        self.focus_slide = from.zip(to).map(|(from, _)| (from, Instant::now()));
        self.drawn_focus = focus;
        self.reveal_focus = true;
    }

    /// Scroll the sidebar the least distance that shows the whole focused
    /// tab, once it has been painted.
    fn reveal_focused_tab(&mut self) {
        if !self.reveal_focus {
            return;
        }
        let Some(focus) = self.drawn_focus.as_ref() else {
            self.reveal_focus = false;
            return;
        };
        let Some(row) = self.tab_bounds.borrow().get(focus).copied() else { return };
        let view = self.sidebar_scroll.bounds();
        if view.size.height <= px(0.0) {
            return;
        }
        self.reveal_focus = false;
        let margin = px(4.0);
        let offset = self.sidebar_scroll.offset();
        let (top, bottom) = (row.top() - margin, row.bottom() + margin);
        let shift = if top < view.top() {
            view.top() - top
        } else if bottom > view.bottom() {
            view.bottom() - bottom
        } else {
            return;
        };
        let max = self.sidebar_scroll.max_offset().y;
        let y = (offset.y + shift).min(px(0.0)).max(-max);
        self.sidebar_scroll.set_offset(point(offset.x, y));
    }

    fn tab_entering(&self) -> bool {
        let now = Instant::now();
        self.tab_entrances
            .values()
            .chain(self.session_entrances.values())
            .any(|&start| now.saturating_duration_since(start) < TAB_ENTER)
    }

    /// Start a tab row sliding towards a new offset.
    fn shift_tab(&mut self, key: (String, u64), to: f32) {
        if self.tab_shifts.get(&key).map_or(0.0, |s| s.1) == to {
            return;
        }
        let from = self.tab_shift(&key);
        self.tab_shifts.insert(key, (from, to, Instant::now()));
    }

    /// Track the pointer over a session's tab rows while a tab is dragged,
    /// sliding the other tabs aside to open a gap where it would land.
    fn drag_tab_over(
        &mut self,
        dragged: (&str, u64),
        row: u64,
        bounds: Bounds<Pixels>,
        y: Pixels,
        cx: &mut Context<Self>,
    ) {
        let (session, tab_id) = dragged;
        if self.tab_drag.as_ref().is_none_or(|d| d.session != session || d.tab_id != tab_id) {
            self.tab_drag =
                Some(TabDrag { session: session.to_string(), tab_id, target: usize::MAX, rows: HashMap::new() });
        }
        let shift = self.tab_shift(&(session.to_string(), row));
        let Some(drag) = self.tab_drag.as_mut() else { return };
        let top = f32::from(bounds.origin.y) - shift;
        drag.rows.entry(row).or_insert((top, f32::from(bounds.size.height)));
        let y = f32::from(y);
        let target = drag.rows.iter().filter(|(id, (top, h))| **id != drag.tab_id && top + h / 2.0 < y).count();
        if target == drag.target {
            return;
        }
        drag.target = target;
        let Some(s) = self.sessions.iter().find(|s| s.name == session) else { return };
        let Some(from) = s.tabs.iter().position(|t| t.id == drag.tab_id) else { return };
        let pitch = drag.rows.get(&drag.tab_id).map_or(0.0, |r| r.1) + TAB_GAP;
        let shifts: Vec<_> = s
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| ((session.to_string(), tab.id), (landing_index(i, from, target) as f32 - i as f32) * pitch))
            .collect();
        for (key, to) in shifts {
            self.shift_tab(key, to);
        }
        cx.notify();
    }

    fn drop_tab(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.tab_drag.take() else { return };
        self.tab_shifts.retain(|(s, _), _| *s != drag.session);
        if drag.target != usize::MAX {
            self.dispatch(Action::MoveTab { session: drag.session, tab_id: drag.tab_id, to: drag.target }, cx);
        }
        cx.notify();
    }

    /// Slide everything back after a drag ends without a drop.
    fn cancel_tab_drag(&mut self) {
        let Some(drag) = self.tab_drag.take() else { return };
        self.tab_shifts.remove(&(drag.session, drag.tab_id));
        let keys: Vec<_> = self.tab_shifts.keys().cloned().collect();
        for key in keys {
            self.shift_tab(key, 0.0);
        }
    }

    fn toggle_collapsed(&mut self, session: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(session) {
            self.collapsed.insert(session.to_string());
        }
        cx.notify();
    }

    /// Tabs reachable with ctrl-tab: every tab of every live, expanded session.
    fn nav_order(&self) -> Vec<(String, u64)> {
        let debug = self
            .debug_view
            .then_some(debug_view::TABS.map(|t| (debug_view::SESSION.to_string(), t.id())))
            .into_iter()
            .flatten();
        debug
            .chain(
                self.sessions
                    .iter()
                    .filter(|s| !self.collapsed.contains(&s.name))
                    .flat_map(|s| s.tabs.iter().map(|t| (s.name.clone(), t.id))),
            )
            .collect()
    }

    /// Go to a tab from `nav_order`, which may be one of box:debug's.
    fn go_to(&mut self, session: &str, tab_id: u64, cx: &mut Context<Self>) {
        if session == debug_view::SESSION {
            if let Some(tab) = debug_view::TABS.into_iter().find(|t| t.id() == tab_id) {
                self.select_debug_tab(tab, cx);
            }
        } else {
            self.select_tab(session, tab_id, cx);
        }
    }

    fn cycle_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        let order = self.nav_order();
        if order.is_empty() {
            return;
        }
        let current = match self.debug_tab {
            Some(tab) => order.iter().position(|(s, id)| s == debug_view::SESSION && *id == tab.id()),
            None => self.active.as_ref().and_then(|name| {
                let session = self.sessions.iter().find(|s| &s.name == name)?;
                let tab = session.tabs.iter().find(|t| t.active)?;
                order.iter().position(|(s, id)| s == name && *id == tab.id)
            }),
        };
        let len = order.len();
        let next = match (current, forward) {
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
            (None, true) => self.first_index_after_active(&order).unwrap_or(0),
            (None, false) => self
                .first_index_after_active(&order)
                .map_or(len - 1, |i| (i + len - 1) % len),
        };
        let (session, tab_id) = order[next].clone();
        self.go_to(&session, tab_id, cx);
    }

    /// When the active session is collapsed, the first nav entry belonging to
    /// a session listed after it.
    fn first_index_after_active(&self, order: &[(String, u64)]) -> Option<usize> {
        let active = self.active.as_ref()?;
        let pos = self.sessions.iter().position(|s| &s.name == active)?;
        let later: HashSet<&str> =
            self.sessions[pos + 1..].iter().map(|s| s.name.as_str()).collect();
        order.iter().position(|(s, _)| later.contains(s.as_str()))
    }

    fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<(&'static str, Action)>,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.dispatch(Action::OpenContextMenu(ContextMenu { position, items }), cx);
    }

    /// The attached client follows a renamed session, so move our state over
    /// to the new name rather than reattaching.
    fn move_session_state(&mut self, from: &str, to: &str) {
        // Never replace another session's terminal: dropping it would
        // detach that session's client.
        if !self.terminals.contains_key(to)
            && let Some(term) = self.terminals.remove(from)
        {
            self.terminals.insert(to.to_string(), term);
        }
        if self.collapsed.remove(from) {
            self.collapsed.insert(to.to_string());
        }
        if let Some(s) = self.sessions.iter_mut().find(|s| s.name == from) {
            s.name = to.to_string();
        }
        if self.active.as_deref() == Some(from) {
            self.active = Some(to.to_string());
        }
    }

    fn rename(&mut self, target: RenameTarget, name: String, cx: &mut Context<Self>) {
        match target {
            RenameTarget::Session(old) => {
                if old == name {
                    return;
                }
                if self.sessions.iter().any(|s| s.name == name) {
                    self.show_error(format!("There's already a session called {name:?}"), cx);
                    return;
                }
                self.move_session_state(&old, &name);
                self.edits += 1;
                let started = self.edits;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let (renamed, sessions) = cx
                        .background_executor()
                        .spawn({
                            let (old, name) = (old.clone(), name.clone());
                            async move { (zellij::rename_session(&old, &name), zellij::list_sessions()) }
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if renamed.is_err() {
                            this.move_session_state(&name, &old);
                        }
                        this.apply_sessions(sessions, started, cx);
                        if let Err(e) = renamed {
                            this.show_error(e.to_string(), cx);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            RenameTarget::Tab { session, tab_id } => {
                if let Some(tab) = self
                    .sessions
                    .iter_mut()
                    .find(|s| s.name == session)
                    .and_then(|s| s.tabs.iter_mut().find(|t| t.id == tab_id))
                {
                    tab.name = name.clone();
                }
                self.edits += 1;
                cx.notify();
                self.run_action(&session, vec!["rename-tab".into(), "--tab-id".into(), tab_id.to_string(), "--".into(), name], cx);
            }
            RenameTarget::Pane { session, pane_id } => {
                self.run_action(&session, vec!["rename-pane".into(), "--pane-id".into(), pane_id, "--".into(), name], cx);
            }
            RenameTarget::RemoteHost => self.pick_remote_session(name, cx),
            RenameTarget::SaveHost { address } => {
                if let Err(e) = zellij::save_host(&name, &address) {
                    self.palette = Some(Palette::rename(RenameTarget::SaveHost { address }, name));
                    self.show_error(format!("Couldn't save the host: {e:#}"), cx);
                }
            }
        }
    }

    /// Ask for a name to save the host of remote session `session` under.
    fn save_remote_host(&mut self, session: &str, cx: &mut Context<Self>) {
        let Some(host) = zellij::split_key(session).0 else { return };
        self.context_menu = None;
        let name = zellij::host_name_suggestion(&host);
        self.palette = Some(Palette::rename(RenameTarget::SaveHost { address: format!("ssh://{host}") }, name));
        cx.notify();
    }

    /// Ask for the address of a host to start a session on, offering the
    /// saved hosts first if there are any.
    fn new_remote_session(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        let hosts = zellij::saved_hosts();
        self.palette = Some(if hosts.is_empty() {
            Palette::rename(RenameTarget::RemoteHost, String::new())
        } else {
            Palette::host_picker(hosts)
        });
        cx.notify();
    }

    /// Ask for the address of a host that isn't saved.
    fn new_host(&mut self, cx: &mut Context<Self>) {
        self.palette = Some(Palette::rename(RenameTarget::RemoteHost, String::new()));
        cx.notify();
    }

    /// Delete a saved host and drop it from the host picker, which becomes
    /// the plain address prompt once no hosts are left.
    fn delete_host(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Err(e) = zellij::delete_host(name) {
            self.show_error(format!("Couldn't delete the host: {e:#}"), cx);
            return;
        }
        if let Some(palette) = &mut self.palette {
            palette.remove_host(name);
            if palette.hosts.as_ref().is_some_and(Vec::is_empty) {
                self.new_host(cx);
            }
        }
        cx.notify();
    }

    /// Offer the sessions running on the host at `address` (e.g.
    /// `ssh://user@example.com`) to attach to, after New Session. They're
    /// listed over ssh in the background while the picker is open.
    fn pick_remote_session(&mut self, address: String, cx: &mut Context<Self>) {
        let host = match zellij::parse_host(&address) {
            Ok(host) => host,
            Err(e) => {
                self.palette = Some(Palette::rename(RenameTarget::RemoteHost, address));
                self.show_error(e.to_string(), cx);
                return;
            }
        };
        self.palette = Some(Palette::remote_session_picker(host.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn({
                let host = host.clone();
                async move { zellij::list_remote_sessions(&host) }
            });
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                let listing = match result {
                    Ok(names) => palette::RemoteListing::Loaded(
                        names
                            .into_iter()
                            .map(|n| {
                                let shown = this.sessions.iter().any(|s| s.name == format!("{host}:{n}"));
                                (n, shown)
                            })
                            .collect(),
                    ),
                    Err(e) => palette::RemoteListing::Failed(format!("{e:#}")),
                };
                if let Some(palette) = &mut this.palette {
                    palette.set_remote_sessions(&host, listing);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Show the running session `name` on `host` and switch to it.
    fn attach_remote_session(&mut self, host: String, name: String, cx: &mut Context<Self>) {
        let key = zellij::add_remote_session(&host, &name);
        if self.sessions.iter().any(|s| s.name == key) {
            self.activate(&key, cx);
            return;
        }
        self.sessions.push(Session { name: key.clone(), tabs: vec![], stale: false, skipped: false });
        self.session_entrances.insert(key.clone(), Instant::now());
        self.pending_sessions.insert(key.clone());
        self.creating.insert(key.clone());
        self.edits += 1;
        cx.notify();
        // Attaching uses box's config on the host, which listing copied
        // over; make sure it's there in case that failed.
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn({
                let host = host.clone();
                async move { zellij::sync_remote_host(&host) }
            });
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                this.creating.remove(&key);
                if let Err(e) = result {
                    eprintln!("box: setting up {host}: {e:#}");
                }
                this.activate(&key, cx);
            });
        })
        .detach();
    }

    /// Start a new session on `host` (e.g. `user@example.com`) and switch
    /// to it. Box shows the sessions it starts or attaches to on a host,
    /// but not the host's other sessions, which keep running when Box
    /// quits and can be attached to again. The session is
    /// started in the background over ssh and attached to once it's up.
    fn start_remote_session(&mut self, host: String, taken: Vec<String>, cx: &mut Context<Self>) {
        let name = new_session_name(|n| {
            taken.iter().any(|t| t == n) || self.sessions.iter().any(|s| s.name == format!("{host}:{n}"))
        });
        let key = zellij::add_remote_session(&host, &name);
        self.sessions.push(Session { name: key.clone(), tabs: vec![], stale: false, skipped: false });
        self.session_entrances.insert(key.clone(), Instant::now());
        self.pending_sessions.insert(key.clone());
        self.creating.insert(key.clone());
        self.edits += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn({
                let key = key.clone();
                async move { zellij::create_remote_session(&key) }
            });
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                this.creating.remove(&key);
                match result {
                    Ok(()) => this.activate(&key, cx),
                    Err(e) => {
                        zellij::forget_remote_session(&key);
                        this.pending_sessions.remove(&key);
                        this.sessions.retain(|s| s.name != key);
                        let mut message = format!("Couldn't start a session on {host}: {e:#}");
                        if message.contains("Permission denied") {
                            message.push_str(". Box needs to log in without a password; try ssh-copy-id.");
                        }
                        this.show_error(message, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Start a new session, first asking which project to use if the user
    /// has any in ~/.config/box/projects. Projects whose session is
    /// already running aren't offered.
    fn new_session(&mut self, cx: &mut Context<Self>) {
        let projects = available_projects(zellij::projects(), |n| self.sessions.iter().any(|s| s.name == n));
        if projects.is_empty() {
            self.start_session(None, cx);
            return;
        }
        self.context_menu = None;
        self.palette = Some(Palette::session_picker(projects));
        cx.notify();
    }

    /// Start a session and switch to it. One from a project is named after
    /// it, and a blank one gets a generated name.
    fn start_session(&mut self, project: Option<zellij::Project>, cx: &mut Context<Self>) {
        let taken = |n: &str| self.sessions.iter().any(|s| s.name == n);
        let name = match &project {
            Some(t) => project_session_name(&t.name, taken),
            None => new_session_name(taken),
        };
        if let Some(t) = project {
            self.pending_projects.insert(name.clone(), t.path);
        }
        self.sessions.push(Session { name: name.clone(), tabs: vec![], stale: false, skipped: false });
        self.session_entrances.insert(name.clone(), Instant::now());
        self.pending_sessions.insert(name.clone());
        self.edits += 1;
        self.activate(&name, cx);
    }

    /// Closes the session, or asks first if any of its tabs have unseen
    /// output or a working agent.
    fn request_close_session(&mut self, session: &str, cx: &mut Context<Self>) {
        use palette::Reason;
        self.update_seen();
        let reasons: Vec<_> = self
            .sessions
            .iter()
            .filter(|s| s.name == session)
            .flat_map(|s| &s.tabs)
            .filter_map(|t| {
                let reason = match self.tab_activity(session, t) {
                    Some(zellij::Activity::Working) => Some(Reason::Working),
                    _ if self.seen.contains(&(session.to_string(), t.id)) => None,
                    Some(zellij::Activity::Done | zellij::Activity::Blocked) => Some(Reason::Unseen),
                    Some(zellij::Activity::Idle) | None => None,
                };
                let reason = reason.or_else(|| {
                    if t.is_suspended() {
                        Some(Reason::Suspended)
                    } else {
                        self.is_suspendable(session, t).then_some(Reason::Command)
                    }
                })?;
                Some((t.id, t.name.clone(), reason))
            })
            .collect();
        if reasons.is_empty() {
            self.close_session(session, cx);
            return;
        }
        self.context_menu = None;
        let target = palette::CloseTarget::Session(session.to_string());
        self.palette = Some(Palette::close_confirm(session.to_string(), target, reasons));
        cx.notify();
    }

    fn close_session(&mut self, session: &str, cx: &mut Context<Self>) {
        self.pending_sessions.remove(session);
        let session = session.to_string();
        let started = self.edits;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    zellij::delete_session(&session)?;
                    if zellij::is_remote(&session) {
                        zellij::forget_remote_session(&session);
                    }
                    zellij::list_sessions()
                })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Err(e) => this.show_error(e.to_string(), cx),
                ok => this.apply_sessions(ok, started, cx),
            });
        })
        .detach();
    }

    /// Stop showing a remote session but leave it running on its host, where
    /// the remote session picker can attach to it again.
    fn detach_session(&mut self, session: &str, cx: &mut Context<Self>) {
        if !zellij::is_remote(session) {
            return;
        }
        self.terminals.remove(session);
        self.pending_sessions.remove(session);
        self.edits += 1;
        let pos = self.sessions.iter().position(|s| s.name == session).unwrap_or(0);
        self.sessions.retain(|s| s.name != session);
        zellij::forget_remote_session(session);
        if self.active.as_deref() == Some(session) {
            self.active = None;
            let next = self.sessions[pos.min(self.sessions.len())..]
                .iter()
                .chain(self.sessions.iter())
                .next()
                .map(|s| s.name.clone());
            if let Some(next) = next {
                self.activate(&next, cx);
            }
        }
        cx.notify();
    }

    /// Save the window geometry and sidebar width once changes settle.
    fn save_window_state(&mut self, cx: &mut Context<Self>) {
        self.window_state_edits += 1;
        let edit = self.window_state_edits;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let Ok(Some(state)) = this.read_with(cx, |this, _| {
                (this.window_state_edits == edit).then_some(window_state::WindowState {
                    bounds: this.window_bounds,
                    sidebar_width: Some(this.sidebar_width),
                    debug_view: this.debug_view,
                })
            }) else {
                return;
            };
            cx.background_executor().spawn(async move { window_state::save(state) }).await;
        })
        .detach();
    }

    /// How far open the sidebar is, from 0 (hidden) to 1 (shown), partway
    /// through a slide.
    fn sidebar_openness(&self) -> f32 {
        let target = if self.sidebar_visible { 1.0 } else { 0.0 };
        let Some((start, from)) = self.sidebar_slide else { return target };
        let t = (start.elapsed().as_secs_f32() / SIDEBAR_SLIDE.as_secs_f32()).min(1.0);
        from + (target - from) * ease_out(t)
    }

    /// How far out the ⌘N badges are, from 0 (hidden) to 1 (shown), partway
    /// through a slide.
    fn badge_openness(&self) -> f32 {
        let target = if self.cmd_held { 1.0 } else { 0.0 };
        let Some((start, from)) = self.badge_slide else { return target };
        let t = (start.elapsed().as_secs_f32() / BADGE_SLIDE.as_secs_f32()).min(1.0);
        from + (target - from) * ease_out(t)
    }

    fn set_cmd_held(&mut self, held: bool) {
        // Turns around from wherever a running slide had got to.
        self.badge_slide = Some((Instant::now(), self.badge_openness()));
        self.cmd_held = held;
    }

    /// How far open the palette is, from 0 (hidden) to 1 (shown), partway
    /// through a fade.
    fn palette_openness(&self) -> f32 {
        let target = if self.palette_was_open { 1.0 } else { 0.0 };
        let Some((start, from)) = self.palette_fade else { return target };
        let duration = if target > from { PALETTE_FADE_IN } else { PALETTE_FADE_OUT };
        let t = (start.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.0);
        from + (target - from) * ease_out(t)
    }

    /// Starts a fade when the palette has opened or closed since the last
    /// render, and keeps a copy of it to fade out.
    fn update_palette_fade(&mut self, window: &mut Window) {
        let open = self.palette.is_some();
        if open != self.palette_was_open {
            // Turns around from wherever a running fade had got to.
            let from = self.palette_openness();
            self.palette_was_open = open;
            self.palette_fade = Some((Instant::now(), from));
        }
        if open {
            self.closing_palette = self.palette.clone();
        }
        let target = if open { 1.0 } else { 0.0 };
        if self.palette_fade.is_some() && self.palette_openness() != target {
            window.request_animation_frame();
        } else {
            self.palette_fade = None;
            if !open {
                self.closing_palette = None;
            }
        }
    }

    fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.palette = match self.palette.as_ref().and_then(|p| p.menu) {
            Some(_) => None,
            None => Some(Palette::settings(None)),
        };
        cx.notify();
    }

    /// Shows the settings picker's highlighted choice, or undoes the
    /// preview once the picker is gone.
    fn sync_preview(&mut self) {
        let choice = self.palette.as_ref().and_then(|p| p.highlighted_choice());
        if choice == self.previewing {
            return;
        }
        match &choice {
            Some(c) => config::preview(|config| c.apply(config)),
            None => config::load(),
        }
        self.previewing = choice;
    }

    fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        self.palette = match self.palette {
            Some(_) => None,
            None => Some(Palette {
                sidebar_visible: self.sidebar_visible,
                pane_zoomed: self.pane_zoomed(),
                debug_view: self.debug_view,
                remote: self.active.as_deref().is_some_and(zellij::is_remote),
                font: self.font_size_changes(),
                ..Palette::default()
            }),
        };
        cx.notify();
    }

    fn run_palette_item(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.take() else { return };
        cx.notify();
        self.apply_palette_outcome(palette.pick(index), cx);
    }

    fn apply_palette_outcome(&mut self, outcome: palette::Outcome, cx: &mut Context<Self>) {
        if matches!(outcome, palette::Outcome::Handled) {
            return;
        }
        if let palette::Outcome::DeleteHost(name) = outcome {
            self.dispatch(Action::DeleteHost(name), cx);
            return;
        }
        self.palette = None;
        let action = match outcome {
            palette::Outcome::Handled | palette::Outcome::DeleteHost(_) => return,
            palette::Outcome::OpenPicker(setting) => {
                self.palette = Some(Palette::picker(setting, self.fonts.clone()));
                return;
            }
            palette::Outcome::Back(setting) => {
                self.palette = Some(Palette::settings(Some(setting)));
                return;
            }
            palette::Outcome::Close => Action::ClosePalette,
            palette::Outcome::Run(id) => match self.command_action(id) {
                Some(action) => action,
                None => return,
            },
            palette::Outcome::Rename(target, name) => Action::Rename(target, name),
            palette::Outcome::JumpToTab(session, tab_id) => Action::SelectTab { session, tab_id },
            palette::Outcome::ConfirmClose(target) => Action::ConfirmClose(target),
            palette::Outcome::NewSession(project) => Action::StartSession(project),
            palette::Outcome::NewRemoteSession(Some(address)) => Action::StartRemoteSession(address),
            palette::Outcome::NewRemoteSession(None) => Action::NewHost,
            palette::Outcome::CreateRemoteSession { host, taken } => Action::CreateRemoteSession { host, taken },
            palette::Outcome::AttachRemoteSession { host, name } => Action::AttachRemoteSession { host, name },
            palette::Outcome::Choose(choice) => Action::ChooseSetting(choice),
        };
        self.dispatch(action, cx);
    }

    /// Open the find bar over the focused pane, or select its query if it's
    /// already open.
    fn open_find(&mut self, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.all_selected = !find.query.is_empty();
            cx.notify();
            return;
        }
        let (Some(session), Some(term)) = (self.active.clone(), self.active_terminal().cloned()) else { return };
        let pane = self.active_tab().and_then(|(_, t)| t.focused_pane()).map(|p| p.id);
        let find = find::Find::new(term.clone(), session.clone(), pane);
        let id = find.id;
        self.find = Some(find);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { zellij::action(&session, &["switch-mode", "enter-search"]) })
                .await;
            // Let the switch reach Box's client before keystrokes do.
            cx.background_executor().timer(Duration::from_millis(30)).await;
            let _ = this.update(cx, |this, cx| {
                let current = this.find.as_mut().filter(|f| f.id == id);
                match (current, result) {
                    (Some(find), Ok(())) => {
                        find.ready = true;
                        if !find.query.is_empty() {
                            find.search();
                        }
                    }
                    (Some(_), Err(e)) => {
                        eprintln!("couldn't start searching: {e}");
                        this.find = None;
                        cx.notify();
                    }
                    // Closed before zellij switched, so switch it back.
                    (None, Ok(())) => term.write(find::CLOSE),
                    (None, Err(_)) => {}
                }
            });
        })
        .detach();
    }

    fn close_find(&mut self, cx: &mut Context<Self>) {
        if let Some(find) = self.find.take() {
            find.close();
            cx.notify();
        }
    }

    /// Close the find bar once focus has left the pane it's searching.
    fn check_find_target(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &self.find else { return };
        let pane = self.active_tab().and_then(|(_, t)| t.focused_pane()).map(|p| p.id);
        if self.active.as_deref() != Some(find.session.as_str()) || (pane.is_some() && pane != find.pane) {
            self.close_find(cx);
        }
    }

    /// Send a mouse event to the active terminal if its program wants it.
    fn send_mouse(&self, event: mouse::Event, position: Point<Pixels>, modifiers: &Modifiers) {
        let (Some(term), Some((col, row))) = (self.active_terminal(), self.cell_at(position)) else {
            return;
        };
        let mods = mouse::Mods { shift: modifiers.shift, alt: modifiers.alt, ctrl: modifiers.control };
        if let Some(bytes) = mouse::encode(event, col, row, mods, term.mouse_mode()) {
            term.write(&bytes);
        }
    }

    fn on_terminal_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        set_a11y_on_terminal(true);
        self.close_find(cx);
        let Some(button) = to_mouse_button(event.button) else { return };
        if button == mouse::Button::Left
            && event.modifiers.platform
            && let Some(link) = self.link_at(event.position)
        {
            cx.stop_propagation();
            let action = match link.target {
                links::Target::Url(url) => Action::OpenUrl(url),
                links::Target::Path { path, line } => Action::OpenFile { path, line },
            };
            self.dispatch(action, cx);
            return;
        }
        if let Some(pane) = self.unfocused_pane_at(event.position) {
            self.dispatch(Action::FocusPane(pane), cx);
        }
        self.mouse_button = Some(button);
        self.send_mouse(mouse::Event::Press(button), event.position, &event.modifiers);
        cx.stop_propagation();
        // A click can move zellij's focus; pick it up for the chrome.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLICK_REFRESH_DELAY).await;
            let Ok(started) = this.read_with(cx, |this, _| this.edits) else { return };
            let result = cx.background_executor().spawn(async { zellij::refresh_sessions() }).await;
            let _ = this.update(cx, |this, cx| this.apply_sessions(result, started, cx));
        })
        .detach();
    }

    fn on_terminal_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        let Some(button) = to_mouse_button(event.button) else { return };
        // on_mouse_up and on_mouse_up_out can't both fire, but only report
        // buttons we saw pressed over the terminal.
        if self.mouse_button.take() == Some(button) {
            self.send_mouse(mouse::Event::Release(button), event.position, &event.modifiers);
        }
    }

    fn on_terminal_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.update_hovered_link(event.position, &event.modifiers, cx);
        let held = event.pressed_button.and_then(to_mouse_button).filter(|_| self.mouse_button.is_some());
        self.send_mouse(mouse::Event::Move(held), event.position, &event.modifiers);
    }

    fn on_terminal_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(geometry) = self.term_geometry.get() else { return };
        self.scroll_lines += match event.delta {
            ScrollDelta::Lines(d) => d.y,
            ScrollDelta::Pixels(d) => d.y / geometry.line_height,
        };
        let lines = self.scroll_lines.trunc();
        self.scroll_lines -= lines;
        let scroll = if lines > 0.0 { mouse::Event::ScrollUp } else { mouse::Event::ScrollDown };
        for _ in 0..lines.abs() as usize {
            self.send_mouse(scroll, event.position, &event.modifiers);
        }
        cx.stop_propagation();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_drag.as_ref().is_some_and(|d| !d.released) {
            cx.stop_propagation();
            if event.keystroke.key == "escape" {
                self.cancel_pane_drag(cx);
            }
            return;
        }
        if self.context_menu.is_some() {
            cx.stop_propagation();
            if event.keystroke.key == "escape" {
                self.dispatch(Action::CloseContextMenu, cx);
            }
            return;
        }
        if let Some(palette) = &mut self.palette {
            cx.stop_propagation();
            let outcome = palette.on_key_down(event);
            self.apply_palette_outcome(outcome, cx);
            cx.notify();
            return;
        }
        if let Some(find) = &mut self.find {
            cx.stop_propagation();
            match find.on_key_down(&event.keystroke) {
                find::Outcome::Handled => {}
                find::Outcome::Changed => find.search(),
                find::Outcome::Older => self.dispatch(Action::FindNext, cx),
                find::Outcome::Newer => self.dispatch(Action::FindPrevious, cx),
                find::Outcome::ToggleCase => self.dispatch(Action::ToggleFindCase, cx),
                find::Outcome::ToggleWord => self.dispatch(Action::ToggleFindWord, cx),
                find::Outcome::Close => self.dispatch(Action::CloseFind, cx),
                find::Outcome::Command(id) => self.run_command(id, cx),
            }
            cx.notify();
            return;
        }
        if let Some(id) = commands::for_keystroke(&event.keystroke) {
            cx.stop_propagation();
            self.run_command(id, cx);
            return;
        }
        if let Some(n) = commands::tab_number(&event.keystroke) {
            cx.stop_propagation();
            if let Some(action) = self.nav_order().get(n - 1).and_then(|(s, id)| self.go_to_action(s, *id)) {
                self.dispatch(action, cx);
            }
            return;
        }
        // A screen reader has its focus elsewhere, so the terminal isn't
        // what's being typed into.
        if !typing_to_terminal(window) {
            cx.stop_propagation();
            return;
        }
        // Leave plain text unhandled so macOS text input gets it: it comes
        // back through the input handler (replace_text_in_range), which is
        // what makes dead keys, press-and-hold accents and IMEs work.
        if keys::is_text_input(&event.keystroke) {
            return;
        }
        // In a held command pane zellij treats Ctrl-C as "close pane", which
        // is too easy to do by accident.
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        if ks.key == "c" && m.control && !m.platform && !m.alt && !m.shift
            && self.active_tab().and_then(|(_, t)| t.focused_pane()).is_some_and(|p| p.is_suspended())
        {
            cx.stop_propagation();
            return;
        }
        if let Some(tab) = self.debug_tab {
            let ks = &event.keystroke;
            let m = &ks.modifiers;
            if tab == debug_view::DebugTab::Logs && m.platform && !m.control && !m.alt && !m.shift {
                match ks.key.as_str() {
                    "c" => self.copy_debug_log(cx),
                    "a" => self.select_all_debug_log(cx),
                    _ => {}
                }
            }
            cx.stop_propagation();
            return;
        }
        let Some(term) = self.active_terminal() else { return };
        if let Some(bytes) = keys::to_bytes(&event.keystroke, term.app_cursor()) {
            term.write(&bytes);
            cx.stop_propagation();
        }
    }

    fn render_tab_row(&self, session: &zellij::Session, tab: &zellij::Tab, show_session: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = session.name.clone();
        let tab_id = tab.id;
        let selected = self.debug_tab.is_none() && self.active.as_deref() == Some(&session.name) && tab.active;
        let look = tab_presentation(tab);
        let row_key = A11yRow::Tab(session.name.clone(), tab_id);
        let hovered = self.hovered_tab.as_ref().is_some_and(|(s, id)| *s == session.name && *id == tab_id)
            || self.a11y_row.as_ref() == Some(&row_key);
        let badge_out = if show_session { 0.0 } else { self.badge_openness() };
        let shortcut = (badge_out > 0.0)
            .then(|| self.nav_order().iter().position(|(s, id)| *s == session.name && *id == tab_id))
            .flatten()
            .filter(|i| *i < 9)
            .map(|i| i + 1);
        let busy = tab.is_busy();
        let theme = crate::config::theme();
        let status: Option<(&'static str, u32)> = if busy {
            Some((SPINNER[self.spinner_frame % SPINNER.len()], theme.accent))
        } else {
            match self.tab_activity(&session.name, tab) {
                Some(zellij::Activity::Blocked) => Some(match tab.alert() {
                    Some(zellij::Alert::Failed) => (FAILED_ICON, theme.error),
                    Some(zellij::Alert::Permission) => (PERMISSION_ICON, theme.error),
                    Some(zellij::Alert::Auth) => (AUTH_ICON, theme.error),
                    Some(zellij::Alert::Question) => (QUESTION_ICON, theme.error),
                    _ => (BLOCKED_ICON, theme.error),
                }),
                Some(zellij::Activity::Done) if self.worked.contains(&(session.name.clone(), tab_id)) => {
                    Some((DONE_ICON, theme.terminal.ansi[10]))
                }
                _ => None,
            }
        };
        let launcher = self.is_suspendable(&session.name, tab);
        let suspended = tab.is_suspended();
        let diff = lazygit_dir(tab).and_then(|d| self.diff_stats.get(d).copied()).filter(|&(a, r)| a + r > 0);
        // Rough width of "+123 -45" at 11px, so the name fades out before it.
        let diff_room = diff.map(|(a, r)| 6.5 * (format!("+{a} -{r}").len() as f32) + 4.0);
        let hover_room = if launcher && !suspended { 2.0 * CLOSE_BUTTON_ROOM } else { CLOSE_BUTTON_ROOM };
        let trailing_room = {
            let base = if hovered { hover_room } else if status.is_some() { CLOSE_BUTTON_ROOM } else { 0.0 }.max(if hovered { 0.0 } else { diff_room.unwrap_or(0.0) });
            match shortcut {
                Some(_) if diff.is_some() && !hovered => base + SHORTCUT_BADGE_ROOM * badge_out,
                Some(_) => base + (SHORTCUT_BADGE_ROOM.max(base) - base) * badge_out,
                None => base,
            }
        };
        let row_bg: Rgba = {
            let theme = crate::config::theme();
            let (window_bg, selected_bg) = (rgb(theme.window_bg), rgb(theme.selected_tab_bg));
            // Mid-slide, match however much of the highlight is behind this
            // row.
            let highlight = if show_session { None } else { self.focus_highlight() };
            match highlight {
                Some(h) => {
                    let key = (session.name.clone(), tab_id);
                    let cover = self.painted_row(&key).map_or(0.0, |row| {
                        let gap = (f32::from(h.origin.y) - f32::from(row.origin.y)).abs();
                        (1.0 - gap / f32::from(row.size.height).max(1.0)).clamp(0.0, 1.0)
                    });
                    lerp_rgba(window_bg, selected_bg, cover)
                }
                None if selected => selected_bg,
                None => window_bg,
            }
        };
        let shift = if show_session { 0.0 } else { self.tab_shift(&(session.name.clone(), tab_id)) };
        let entrance = self.tab_entrance(&(session.name.clone(), tab_id));
        let lifted = !show_session
            && self.tab_drag.as_ref().is_some_and(|d| d.session == session.name && d.tab_id == tab_id);
        let drag = (!show_session).then(|| DraggedTab {
            session: session.name.clone(),
            tab_id,
            icon: look.icon,
            badge: look.badge,
            name: look.name.to_string(),
            width: self.sidebar_width - 16.0,
        });
        let state = if suspended {
            Some("suspended")
        } else if busy {
            Some("working")
        } else {
            match self.tab_activity(&session.name, tab) {
                Some(zellij::Activity::Blocked) => Some(match tab.alert() {
                    Some(zellij::Alert::Failed) => "failed",
                    Some(zellij::Alert::Permission) => "needs permission",
                    Some(zellij::Alert::Auth) => "needs authentication",
                    Some(zellij::Alert::Question) => "has a question",
                    _ => "blocked",
                }),
                Some(zellij::Activity::Done) if self.worked.contains(&(session.name.clone(), tab_id)) => Some("done"),
                _ => None,
            }
        };
        let description = [
            look.detail.as_ref().map(|d| d.to_string()),
            show_session.then(|| session.name.clone()),
            state.map(String::from),
            diff.map(|(a, r)| format!("{a} lines added, {r} removed")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        let nav_shortcut = self
            .nav_order()
            .iter()
            .position(|(s, id)| *s == session.name && *id == tab_id)
            .filter(|i| *i < 9)
            .map(|i| format!("⌘{}", i + 1));
        let tab_name = look.name.to_string();
        div()
            .id(SharedString::from(format!("tab-{}-{tab_id}", session.name)))
            .relative()
            .top(px(shift))
            .left(px((1.0 - entrance) * TAB_ENTER_OFFSET))
            .when(entrance < 1.0, |d| d.opacity(entrance))
            .when(lifted, |d| d.opacity(0.0))
            .flex()
            .items_center()
            .gap_2()
            .px(px(TAB_PADDING_X))
            .py_1()
            .map(|d| if show_session { d.py_1p5().rounded_xl() } else { d.rounded_full() })
            .text_sm()
            .text_color(rgb(if selected || hovered { crate::config::theme().tab_text_bright } else { crate::config::theme().tab_text }))
            .when(selected && (show_session || self.focus_slide.is_none()), |d| d.bg(rgb(crate::config::theme().selected_tab_bg)))
            .on_hover({
                let key = (session.name.clone(), tab_id);
                cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.hovered_tab = Some(key.clone());
                    } else if this.hovered_tab.as_ref() == Some(&key) {
                        this.hovered_tab = None;
                    }
                    cx.notify();
                })
            })
            .group(SharedString::from(format!("tab-row-{}-{tab_id}", session.name)))
            .when(!show_session, |row| {
                let bounds = self.tab_bounds.clone();
                let key = (session.name.clone(), tab_id);
                row.child(
                    gpui::canvas(move |b, _, _| { bounds.borrow_mut().insert(key, b); }, |_, _, _, _| {})
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                )
            })
            .map(|row| {
                if !suspended {
                    return row.child(nerd_badge(look.icon, look.badge));
                }
                // A suspended tab's ▶ badge is its Run button.
                let name = session.name.clone();
                row.child(
                    div()
                        .id(SharedString::from(format!("run-{}-{tab_id}", session.name)))
                        .flex_none()
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(|d| d.opacity(0.75))
                        .with_tooltip("Run", None)
                        .aria_label(format!("Run {tab_name}"))
                        .map(|d| self.track_a11y_row(d, Some(row_key.clone()), cx))
                        .child(nerd_badge(look.icon, look.badge))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.dispatch(Action::ToggleSuspended { session: name.clone(), tab_id }, cx);
                        })),
                )
            })
            .child(
                // The tab's accessibility node is its name rather than the
                // whole row, so the row's buttons are its siblings and not
                // hidden inside it.
                div()
                    .id(SharedString::from(format!("tab-name-{}-{tab_id}", session.name)))
                    .map(|d| self.track_a11y_row(d, Some(row_key.clone()), cx))
                    .role(Role::Tab)
                    .aria_label(tab_name.clone())
                    .aria_selected(selected)
                    .when(!description.is_empty(), |d| d.aria_description(description))
                    .when_some(nav_shortcut, |d, s| d.aria_keyshortcuts(s))
                    .on_a11y_action(AccessibleAction::Click, {
                        let (this, name) = (cx.entity().downgrade(), session.name.clone());
                        move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.dispatch(Action::SelectTab { session: name.clone(), tab_id }, cx));
                        }
                    })
                    .flex_1()
                    .relative()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_1()
                            .text_size(px(13.0))
                            .when(suspended, |d| d.italic())
                            .child(look.name)
                            .children(
                                look.detail
                                    .map(|d| div().text_xs().text_color(rgb(crate::config::theme().muted_text)).child(d)),
                            ),
                    )
                    .when(show_session, |d| {
                        d.child(
                            div().text_xs().text_color(rgb(crate::config::theme().muted_text)).child(session.name.clone()),
                        )
                    })
                    .child({
                        let bg = row_bg;
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .flex()
                            .child(div().w(px(TAB_FADE_WIDTH)).h_full().bg(linear_gradient(
                                90.,
                                linear_color_stop(Rgba { a: 0.0, ..bg }, 0.),
                                linear_color_stop(bg, 1.),
                            )))
                            .child(
                                div()
                                    .h_full()
                                    .bg(bg)
                                    .when(trailing_room > 0.0, |d| d.w(px(trailing_room))),
                            )
                    }),
            )
            .when_some(status.filter(|_| !hovered && diff.is_none() && shortcut.is_none()), |d, (glyph, color)| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(TAB_PADDING_X))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(20.0))
                                .text_color(rgb(color))
                                .map(|d| if SPINNER.contains(&glyph) { d.child(glyph) } else { d.child(nerd_icon(glyph)) }),
                        ),
                )
            })
            .when_some(diff.filter(|_| !hovered), |d, (added, removed)| {
                let theme = crate::config::theme();
                // The ⌘N badges push this left, under a fade that's
                // stronger the further left it gets.
                let out = if shortcut.is_some() { badge_out } else { 0.0 };
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(TAB_PADDING_X + SHORTCUT_BADGE_ROOM * out))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .relative()
                                .flex()
                                .gap_1()
                                .text_size(px(11.0))
                                .child(div().text_color(rgb(theme.terminal.ansi[10])).child(format!("+{added}")))
                                .child(div().text_color(rgb(theme.terminal.ansi[9])).child(format!("-{removed}")))
                                .when(out > 0.0, |d| {
                                    d.child(div().absolute().inset_0().bg(linear_gradient(
                                        90.,
                                        linear_color_stop(Rgba { a: (2.0 * out).min(1.0), ..row_bg }, 0.),
                                        linear_color_stop(Rgba { a: out, ..row_bg }, 1.),
                                    )))
                                }),
                        ),
                )
            })
            .when_some(shortcut, |d, n| {
                let theme = crate::config::theme();
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(TAB_PADDING_X - SHORTCUT_BADGE_ROOM * (1.0 - badge_out)))
                        .opacity(badge_out)
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .px_1p5()
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(rgb(theme.muted_text))
                                .text_size(px(11.0))
                                .text_color(rgb(theme.muted_text))
                                .child(format!("⌘{n}")),
                        ),
                )
            })
            .child({
                let name = session.name.clone();
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(TAB_PADDING_X))
                    .flex()
                    .items_center()
                    .invisible()
                    .when(shortcut.is_none(), |d| {
                        d.group_hover(
                            SharedString::from(format!("tab-row-{}-{tab_id}", session.name)),
                            |s| s.visible(),
                        )
                        .when(hovered, |d| d.visible())
                    })
                    .when(launcher && !suspended, |d| {
                        let name = session.name.clone();
                        d.child(nerd_icon_button(format!("suspend-{}-{tab_id}", session.name), PAUSE_ICON, "Suspend", None).aria_label(format!("Suspend {tab_name}")).map(|d| self.track_a11y_row(d, Some(row_key.clone()), cx)).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.dispatch(Action::ToggleSuspended { session: name.clone(), tab_id }, cx);
                            }),
                        ))
                    })
                    .child(icon_button(format!("close-{}-{tab_id}", session.name), "×", "Close Tab", None).aria_label(format!("Close {tab_name}")).map(|d| self.track_a11y_row(d, Some(row_key.clone()), cx)).on_click(
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.dispatch(Action::CloseTab { session: name.clone(), tab_id }, cx);
                        }),
                    ))
            })
            .on_mouse_down(MouseButton::Right, {
                let session = session.name.clone();
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let mut items = vec![];
                    if launcher {
                        let label = if suspended { "Run Command" } else { "Suspend Command" };
                        items.push((label, Action::ToggleSuspended { session: session.clone(), tab_id }));
                    }
                    items.push(("Rename Tab", Action::RenameTab { session: session.clone(), tab_id }));
                    items.push(("Close Tab", Action::CloseTab { session: session.clone(), tab_id }));
                    this.open_context_menu(e.position, items, cx)
                })
            })
            .when_some(drag, |row, drag| {
                let session = session.name.clone();
                row.on_drag(drag, |drag, _, _, cx| {
                    cx.new(|_| DraggedTab { session: drag.session.clone(), name: drag.name.clone(), ..*drag })
                })
                .on_drag_move(cx.listener(move |this, e: &gpui::DragMoveEvent<DraggedTab>, _, cx| {
                    let drag = e.drag(cx);
                    if drag.session == session {
                        let dragged = (drag.session.clone(), drag.tab_id);
                        this.drag_tab_over((&dragged.0, dragged.1), tab_id, e.bounds, e.event.position.y, cx);
                    }
                }))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.dispatch(Action::SelectTab { session: name.clone(), tab_id }, cx)))
    }
    fn render_session_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let measured = self.tab_list_bounds.clone();
        let mut list = div()
            .relative()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_2()
            .child(gpui::canvas(move |b, _, _| measured.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .children(self.focus_highlight().map(|h| {
                div()
                    .absolute()
                    .left(h.origin.x)
                    .top(h.origin.y)
                    .w(h.size.width)
                    .h(h.size.height)
                    .rounded_full()
                    .bg(rgb(crate::config::theme().selected_tab_bg))
            }));
        let debug = self.debug_view;
        if debug {
            list = list.child(self.render_debug_rows(cx));
        }
        for (i, (session, leaving)) in with_departed(self.sessions.iter(), &self.departed_sessions).into_iter().enumerate() {
            let collapsed = self.collapsed.contains(&session.name);
            let name = session.name.clone();
            let toggle_name = session.name.clone();
            let entrance = self.session_entrance(&session.name);
            let leaving_suffix = if leaving < 1.0 { "-leaving" } else { "" };
            // Each session's heading and tabs, together for screen readers.
            let mut group = div()
                .id(SharedString::from(format!("session-group-{name}{leaving_suffix}")))
                .role(Role::Group).map(a11y_focusable)
                .aria_label(name.clone())
                .flex()
                .flex_col()
                .gap_0p5();
            group = group.child(
                div()
                    .id(SharedString::from(format!("session-{name}{leaving_suffix}")))
                    .relative()
                    .left(px((1.0 - entrance) * TAB_ENTER_OFFSET))
                    .when(entrance < 1.0, |d| d.opacity(entrance))
                    .when(leaving < 1.0, |d| d.opacity(leaving))
                    .flex()
                    .items_center()
                    .justify_between()
                    .when(i > 0 || debug, |d| d.mt_2())
                    .pl(px(TAB_PADDING_X))
                    .pr_2()
                    .py_1()
                    .rounded_full()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(crate::config::theme().muted_text))
                    .group(SharedString::from(format!("session-row-{name}")))
                    .child(
                        div()
                            .id(SharedString::from(format!("session-name-{name}{leaving_suffix}")))
                            .map(|d| self.track_a11y_row(d, Some(A11yRow::Session(session.name.clone())), cx))
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(name.clone())
                            .aria_expanded(!collapsed)
                            .when(self.is_stuck(&session.name), |d| d.aria_description("not responding"))
                            .on_a11y_action(AccessibleAction::Click, {
                                let (this, name) = (cx.entity().downgrade(), name.clone());
                                move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| this.dispatch(Action::ActivateSession(name.clone()), cx));
                                }
                            })
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(session.name.clone())
                            .when(
                            self.is_stuck(&session.name),
                            |d| {
                                d.child(
                                    div()
                                        .font_weight(gpui::FontWeight::NORMAL)
                                        .text_color(rgb(crate::config::theme().error))
                                        .child("not responding"),
                                )
                            },
                        ),
                    )
                    .map(|row| {
                        let group = SharedString::from(format!("session-row-{name}"));
                        let session_key = A11yRow::Session(session.name.clone());
                        let new_tab_name = session.name.clone();
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .invisible()
                                .group_hover(group, |s| s.visible())
                                .when(self.a11y_row.as_ref() == Some(&session_key), |d| d.visible())
                                .child(
                                    nerd_icon_button(format!("new-tab-{name}"), ADD_ICON, "New Tab", None)
                                        .aria_label(format!("New Tab in {name}"))
                                        .map(|d| self.track_a11y_row(d, Some(session_key.clone()), cx))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.dispatch(Action::NewTab(new_tab_name.clone()), cx);
                                        })),
                                )
                                .child(
                                    nerd_icon_button(
                                        format!("collapse-{name}"),
                                        if collapsed { CHEVRON_RIGHT_ICON } else { CHEVRON_DOWN_ICON },
                                        if collapsed { "Expand" } else { "Collapse" },
                                        None,
                                    )
                                    .aria_label(format!("{} {name}", if collapsed { "Expand" } else { "Collapse" }))
                                    .map(|d| self.track_a11y_row(d, Some(session_key.clone()), cx))
                                    .aria_expanded(!collapsed)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.dispatch(Action::ToggleCollapsed(toggle_name.clone()), cx);
                                    })),
                                ),
                        )
                    })
                    .on_mouse_down(MouseButton::Right, {
                        let name = session.name.clone();
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            let mut items = vec![
                                ("New Tab in Session", Action::NewTab(name.clone())),
                                ("Rename Session", Action::RenameSession(name.clone())),
                            ];
                            if zellij::is_remote(&name) {
                                items.push(("Save Remote Host", Action::SaveRemoteHost(name.clone())));
                            }
                            if zellij::is_remote(&name) {
                                items.push(("Detach Session", Action::DetachSession(name.clone())));
                                items.push(("Delete Session", Action::CloseSession(name.clone())));
                            } else {
                                items.push(("Close Session", Action::CloseSession(name.clone())));
                            }
                            this.open_context_menu(e.position, items, cx)
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.dispatch(Action::ActivateSession(name.clone()), cx))),
            );
            if collapsed {
                list = list.child(group);
                continue;
            }
            let departed = self.departed_tabs.get(&session.name).map_or(&[][..], |d| d.as_slice());
            let tabs = if leaving < 1.0 {
                session.tabs.iter().map(|t| (t, None)).collect()
            } else {
                with_departed_rows(session.tabs.iter(), departed)
            };
            for (tab, gone) in tabs {
                let row = self.render_tab_row(session, tab, false, cx);
                group = group.child(match gone {
                    _ if leaving < 1.0 => div().opacity(leaving).child(row).into_any_element(),
                    None => row.into_any_element(),
                    Some(d) => {
                        let collapse = d.collapse();
                        div()
                            .opacity(d.opacity())
                            .when_some(d.height.filter(|_| collapse > 0.0), |div, h| {
                                div.h(px(h * (1.0 - collapse))).mt(px(-ROW_GAP * collapse)).overflow_hidden()
                            })
                            .child(row)
                            .into_any_element()
                    }
                });
            }
            list = list.child(group);
        }
        list
    }

    /// `box:debug` in the session list: a heading and a row for each of
    /// its tabs, looking like a session's.
    fn render_debug_rows(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = crate::config::theme();
        let mut rows = div().id("debug-group").role(Role::Group).map(a11y_focusable).aria_label(debug_view::SESSION).flex().flex_col().gap_0p5().child(
            div()
                .id("debug-session")
                .role(Role::Heading).map(a11y_focusable)
                .aria_level(2)
                .aria_label(debug_view::SESSION)
                .pl(px(TAB_PADDING_X))
                .pr_2()
                .py_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme.muted_text))
                .child(debug_view::SESSION),
        );
        let badge_out = self.badge_openness();
        let order = if badge_out > 0.0 { self.nav_order() } else { vec![] };
        for tab in debug_view::TABS {
            let key = (debug_view::SESSION.to_string(), tab.id());
            let shortcut = order.iter().position(|k| *k == key).filter(|i| *i < 9).map(|i| i + 1);
            let selected = self.debug_tab == Some(tab);
            let hovered = self.hovered_tab.as_ref() == Some(&key);
            let bounds = self.tab_bounds.clone();
            let bounds_key = key.clone();
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("debug-tab-{}", tab.id())))
                    .role(Role::Tab).map(a11y_focusable)
                    .aria_label(tab.name())
                    .aria_selected(selected)
                    .when_some(shortcut, |d, n| d.aria_keyshortcuts(format!("⌘{n}")))
                    .relative()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(TAB_PADDING_X))
                    .py_1()
                    .rounded_full()
                    .text_size(px(13.0))
                    .text_color(rgb(if selected || hovered { theme.tab_text_bright } else { theme.tab_text }))
                    .when(selected && self.focus_slide.is_none(), |d| d.bg(rgb(theme.selected_tab_bg)))
                    .child(
                        gpui::canvas(move |b, _, _| { bounds.borrow_mut().insert(bounds_key, b); }, |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .child(nerd_badge(tab.icon(), tab.badge()))
                    .child(tab.name())
                    .child({
                        let summary = match tab {
                            debug_view::DebugTab::Logs => debug_view::type_counts()
                                .into_iter()
                                .filter(|(n, _)| *n != 0)
                                .map(|(n, color)| (n.to_string(), color))
                                .collect(),
                            debug_view::DebugTab::Latency => match zellij::debug::recent_avg_ms() {
                                Some(ms) => {
                                    let color = if ms >= 1_000 { theme.terminal.ansi[11] } else { theme.tab_text_bright };
                                    vec![(format!("{ms}ms"), color)]
                                }
                                None => vec![],
                            },
                        };
                        let out = if shortcut.is_some() { badge_out } else { 0.0 };
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(TAB_PADDING_X + SHORTCUT_BADGE_ROOM * out))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(11.0))
                            .children(summary.into_iter().map(|(text, color)| div().text_color(rgb(color)).child(text)))
                    })
                    .when_some(shortcut, |d, n| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .right(px(TAB_PADDING_X - SHORTCUT_BADGE_ROOM * (1.0 - badge_out)))
                                .opacity(badge_out)
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .px_1p5()
                                        .rounded(px(5.0))
                                        .border_1()
                                        .border_color(rgb(theme.muted_text))
                                        .text_size(px(11.0))
                                        .text_color(rgb(theme.muted_text))
                                        .child(format!("⌘{n}")),
                                ),
                        )
                    })
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_tab = Some(key.clone());
                        } else if this.hovered_tab.as_ref() == Some(&key) {
                            this.hovered_tab = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.dispatch(Action::SelectDebugTab(tab), cx))),
            );
        }
        rows
    }

    fn select_debug_tab(&mut self, tab: debug_view::DebugTab, cx: &mut Context<Self>) {
        if self.debug_tab.is_none()
            && let Some(old) = self.active_terminal()
        {
            old.report_focus(false);
        }
        self.debug_tab = Some(tab);
        self.close_find(cx);
        cx.notify();
    }

    fn render_activity_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut list = div().flex().flex_col().gap_0p5().p_2();
        let mut tabs: Vec<_> = self
            .sessions
            .iter()
            .flat_map(|s| {
                s.tabs.iter().filter_map(move |t| {
                    Some((self.tab_activity(&s.name, t).filter(|a| *a != zellij::Activity::Idle)?, s, t))
                })
            })
            .collect();
        tabs.sort_by_key(|(a, _, _)| *a);
        if tabs.is_empty() {
            return list.child(
                div()
                    .px(px(TAB_PADDING_X))
                    .py_1()
                    .text_xs()
                    .text_color(rgb(crate::config::theme().muted_text))
                    .child(a11y_text("no-activity", "No agent activity")),
            );
        }
        let mut current = None;
        for (activity, session, tab) in tabs {
            if current != Some(activity) {
                let label = match activity {
                    zellij::Activity::Blocked => "Blocked",
                    zellij::Activity::Working => "Working",
                    zellij::Activity::Done => "Done",
                    zellij::Activity::Idle => "Idle",
                };
                list = list.child(
                    div()
                        .id(SharedString::from(format!("activity-{label}")))
                        .role(Role::Heading).map(a11y_focusable)
                        .aria_level(2)
                        .aria_label(label)
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .when(current.is_some(), |d| d.mt_2())
                        .pl(px(TAB_PADDING_X))
                        .py_1()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(crate::config::theme().muted_text))
                        .child(label)
                        .when(activity == zellij::Activity::Blocked, |d| {
                            d.child(div().size(px(5.0)).rounded_full().bg(rgb(crate::config::theme().error)))
                        }),
                );
                current = Some(activity);
            }
            list = list.child(self.render_tab_row(session, tab, true, cx));
        }
        list
    }

    /// The terminal area: the terminal, with pane chrome and resize
    /// handles over it. Rendered by `TerminalPane`.
    fn render_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let focused = self.focus.is_focused(window);
        self.update_program_demand(window);
        if self.palette_fade.is_some() {
            window.request_animation_frame();
        }
        if !self.debug_view {
            self.debug_tab = None;
        }
        if let Some(tab) = self.debug_tab {
            return self.render_debug(tab, cx);
        }
        if self.zellij_missing {
            return self.render_missing_zellij(cx);
        }
        if self.pane_regions().is_some() {
            self.update_pane_boxes(window);
        }
        let regions = self.painted_regions();
        let has_regions = regions.is_some();
        let chrome = self.has_pane_frames();
        // Keep the grid's size while a layout change is pending.
        if regions.is_some() {
            self.reserved_y = self.reserved_height();
        } else if !chrome {
            self.reserved_y = px(0.0);
        }
        let mut program = self.focused_program();
        if let Some(wait) = self.last_program.borrow_mut().goes_in(Instant::now()) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this: &mut Self, cx| {
                    this.take_program_announcements(cx);
                    this.observe_output(cx);
                    cx.notify();
                });
            })
            .detach();
        }
        if let Some(wait) = self.settled.update(program.as_mut(), Instant::now()) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        match self.active_terminal() {
            Some(term) => div()
                .id("terminal")
                .map(|d| self.track_a11y_row(d, None, cx))
                .role(Role::Terminal)
                .a11y_synthetic_children({
                    // Always present under the same id, so a new value is
                    // an update AccessKit announces, not a new node.
                    let value = self.live_output.clone();
                    let cursor_line = self.cursor_line.clone();
                    let (said, assertive) = self.program_announcement.clone();
                    let program = program.map(|p| {
                        let cells = self.program_cells(window.scale_factor());
                        (p, cells)
                    });
                    move |builder| {
                        let id = builder.synthetic_node_id("program-announcement");
                        let mut node = accesskit::Node::new(accesskit::Role::Label);
                        node.set_value(said);
                        node.set_live(if assertive { accesskit::Live::Assertive } else { accesskit::Live::Polite });
                        builder.push_child(id, node);
                        let mut is_container = false;
                        if let Some((program, cells)) = program {
                            program.graft(builder, cells);
                            if program.replaces_cells() {
                                return;
                            }
                            is_container = program.is_container();
                        }
                        let id = builder.synthetic_node_id("output");
                        let mut node = accesskit::Node::new(accesskit::Role::Label);
                        node.set_value(value);
                        node.set_live(accesskit::Live::Assertive);
                        builder.push_child(id, node);
                        // With a text run the terminal is a text area to
                        // VoiceOver, which echoes typing as the line and
                        // caret change.
                        if let Some((text, caret)) = cursor_line.filter(|_| !is_container) {
                            let id = builder.synthetic_node_id("cursor-line");
                            let mut run = accesskit::Node::new(accesskit::Role::TextRun);
                            run.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
                            run.set_value(text);
                            builder.push_child(id, run);
                            let caret = accesskit::TextPosition { node: id, character_index: caret };
                            builder.parent_node().set_text_selection(accesskit::TextSelection { anchor: caret, focus: caret });
                        }
                    }
                })
                .aria_label(self.active_tab().map_or("Terminal".to_string(), |(_, tab)| tab_presentation(tab).name.to_string()))
                // Keyboard focus stays on the workspace, so the terminal
                // claims it for screen readers unless an overlay has it.
                .when(self.palette.is_none() && self.closing_palette.is_none() && self.find.is_none(), |d| {
                    d.aria_active_descendant()
                })
                .size_full()
                .when(!chrome, |d| {
                    d.px_1()
                        .pb_1()
                        // Half a terminal line of space below the pane title.
                        .pt(px((self.font_size() * terminal_view::LINE_HEIGHT / 2.0).round()))
                })
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_terminal_mouse_down))
                .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_terminal_mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::on_terminal_mouse_down))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_terminal_mouse_up))
                .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_terminal_mouse_up))
                .on_mouse_up(MouseButton::Right, cx.listener(Self::on_terminal_mouse_up))
                .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_terminal_mouse_up))
                .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_terminal_mouse_up))
                .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_terminal_mouse_up))
                .on_mouse_move(cx.listener(Self::on_terminal_mouse_move))
                .on_scroll(cx.listener(Self::on_terminal_scroll))
                .when(self.hovered_link.is_some(), |d| d.cursor_pointer())
                .relative()
                .children(if regions.is_some() { self.render_pane_chrome(cx) } else { vec![] })
                .child(terminal_view::terminal_element(
                    term.clone(),
                    focused,
                    self.term_geometry.clone(),
                    regions,
                    self.reserved_y,
                    self.hidden_rows(),
                    self.active_tab().and_then(|(_, tab)| tab.bottom_bar()).map(|p| p.pane_y),
                    self.frozen.as_ref().map(|f| f.snapshot.clone()),
                    self.overlay_dim(),
                    self.hovered_link.as_ref().map(|l| l.spans.clone()),
                    self.font_size(),
                ))
                .child({
                    let (focus, entity) = (self.focus.clone(), cx.entity());
                    gpui::canvas(
                        |_, _, _| {},
                        move |bounds, _, window, cx| {
                            window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx)
                        },
                    )
                    .absolute()
                    .size_full()
                })
                .child({
                    let program = self.focused_program();
                    gpui::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let Some(program) = program.filter(|_| window.is_a11y_active()) else { return };
                            for (id, node, action, target) in program.actions() {
                                let program = program.clone();
                                window.on_a11y_action(id, action, move |data, _, _| match target {
                                    semantic::Target::Program => program.act(node, action, data),
                                    semantic::Target::TerminalFocus => set_a11y_on_terminal(true),
                                });
                            }
                        },
                    )
                    .absolute()
                    .size_full()
                })
                .children(if has_regions { self.render_pane_handles(cx) } else { vec![] })
                .children(self.render_find(chrome, cx))
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(crate::config::theme().muted_text))
                .child(gpui::text!(id = "no-session", "No zellij session"))
                .into_any_element(),
        }
    }

    /// The main area when zellij isn't installed: what to do about it.
    fn render_missing_zellij(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = crate::config::theme();
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .px_3()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(rgb(theme.panel_border))
                .text_sm()
                .text_color(rgb(theme.tab_text_bright))
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(theme.button_hover_bg)))
                .child(label)
        };
        let install = "brew install zellij";
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .max_w(px(460.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .text_color(rgb(theme.tab_text))
                    .child(div().text_lg().text_color(rgb(theme.tab_text_bright)).child(gpui::text!(id = "zellij-missing-title", "Zellij isn't installed")))
                    .child(div().text_sm().child(gpui::text!(
                        id = "zellij-missing-body",
                        "Box runs your sessions in Zellij, so it needs Zellij installed. Install it with Homebrew, \
                         and Box will carry on as soon as it's there."
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(rgb(theme.panel_bg))
                                    .border_1()
                                    .border_color(rgb(theme.panel_border))
                                    .font_family(crate::config::get().font_family.clone())
                                    .text_sm()
                                    .text_color(rgb(theme.tab_text_bright))
                                    .child(gpui::text!(id = "zellij-install-command", install)),
                            )
                            .child(button("zellij-copy-install", "Copy").on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(install.into()))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("zellij-retry", "Try Again").on_click(cx.listener(|this, _, _, cx| {
                                this.zellij_missing = zellij::locate().is_none();
                                cx.notify();
                            })))
                            .child(
                                button("zellij-website", "zellij.dev")
                                    .on_click(|_, _, _| open_url("https://zellij.dev".into())),
                            ),
                    )
                    .child(
                        div()
                            .pt_2()
                            .text_xs()
                            .text_color(rgb(theme.muted_text))
                            .child(gpui::text!(id = "zellij-search-heading", "Box looked for it in:"))
                            .children(env::zellij_search_dirs().into_iter().enumerate().map(|(i, d)| div().pl_2().child(gpui::text!(id = ("zellij-search-dir", i), d)))),
                    ),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = if self.activity_view { self.render_activity_list(cx) } else { self.render_session_list(cx) };
        if let Some(err) = crate::config::error() {
            list = list.child(div().p_2().text_xs().text_color(rgb(crate::config::theme().error)).child(a11y_text("config-error", err)));
        }
        for (i, err) in self.poll_error.iter().chain(&self.slow_zellij_note()).chain(&self.error).enumerate() {
            list = list.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(rgb(crate::config::theme().error))
                    .child(a11y_text(("sidebar-error", i), err.clone())),
            );
        }

        // Top padding moves the centre of the rest of the header down to the
        // traffic lights' centre.
        let traffic_lights_centre = TITLEBAR_CENTRE_Y;
        let has_new_activity = self.sessions.iter().any(|s| {
            s.tabs.iter().any(|t| {
                matches!(self.tab_activity(&s.name, t), Some(zellij::Activity::Blocked | zellij::Activity::Done))
            })
        });
        let eye_icon = if has_new_activity { EYE_PLUS_ICON } else { EYE_ICON };
        let header = div()
            .h(px(SIDEBAR_HEADER_HEIGHT))
            .pt(px(2.0 * traffic_lights_centre - SIDEBAR_HEADER_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .pl_2()
            .pr_3()
            .gap_1p5()
            .child(
                sidebar_header_button("sidebar-activity", eye_icon, if self.activity_view { "Hide Activity" } else { "Show Activity" }, Some(CommandId::ToggleActivity), self.activity_view, 15.0)
                    .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::ToggleActivity, cx))),
            )
            .child(
                sidebar_header_button("sidebar-palette", COMMAND_ICON, "Command Palette", Some(CommandId::CommandPalette), false, 12.0)
                    .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::CommandPalette, cx))),
            )
            .child(
                sidebar_header_button("sidebar-new-tab", PLUS_ICON, "New Tab", Some(CommandId::NewTab), false, 12.0)
                    .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::NewTab, cx))),
            );

        let handle = div()
            .id("sidebar-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(-3.0))
            .w(px(6.0))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.resizing_sidebar = true;
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.dispatch(Action::ResizeSidebar(SIDEBAR_WIDTH), cx);
                }
            }));

        div()
            .w(px(self.sidebar_width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .relative()
            .child(header)
            .child(
                div()
                    .id("sidebar")
                    .role(Role::Group).map(a11y_focusable)
                    .aria_label(if self.activity_view { "Activity" } else { "Sessions" })
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.sidebar_scroll)
                    .on_drop(cx.listener(|this, _: &DraggedTab, _, cx| this.drop_tab(cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            let mut items = vec![];
                            if let Some(session) = this.active.clone() {
                                items.push(("New Tab", Action::NewTab(session)));
                            }
                            items.push(("New Session", Action::NewSession));
                            this.open_context_menu(e.position, items, cx)
                        }),
                    )
                    .child(list),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .child(
                        sidebar_footer_button("sidebar-new-session", SELECT_MULTIPLE_ICON, "New Session", CommandId::NewSession, self.footer_bounds[0].clone())
                            .on_click(cx.listener(|this, _, _, cx| this.dispatch(Action::NewSession, cx))),
                    )
                    .child(
                        sidebar_footer_button("sidebar-new-remote", REMOTE_ICON, "New Remote Session", CommandId::NewRemoteSession, self.footer_bounds[1].clone())
                            .on_click(cx.listener(|this, _, _, cx| this.dispatch(Action::NewRemoteSession, cx))),
                    ),
            )
            .child(handle)
    }
}

/// The projects whose session isn't already running.
fn available_projects(
    projects: Vec<zellij::Project>,
    taken: impl Fn(&str) -> bool,
) -> Vec<zellij::Project> {
    projects.into_iter().filter(|t| !taken(&project_base_name(&t.name))).collect()
}

/// The session name for `project`, made safe to pass to zellij.
fn project_base_name(project: &str) -> String {
    let name: String = project.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    let name = name.trim_start_matches('-');
    if name.is_empty() { "session".into() } else { name.into() }
}

/// The project's session name, or `name-2`, `name-3`… if a session with
/// that name started after the picker opened.
fn project_session_name(project: &str, taken: impl Fn(&str) -> bool) -> String {
    let name = project_base_name(project);
    (1..).map(|i| if i == 1 { name.to_string() } else { format!("{name}-{i}") }).find(|n| !taken(n)).unwrap()
}

/// A zellij-style "adjective-noun" name not already taken.
fn new_session_name(taken: impl Fn(&str) -> bool) -> String {
    const ADJECTIVES: [&str; 12] =
        ["amber", "brave", "calm", "eager", "fuzzy", "gentle", "jolly", "lucky", "mellow", "nimble", "quiet", "witty"];
    const NOUNS: [&str; 12] =
        ["badger", "comet", "falcon", "harbor", "lantern", "maple", "otter", "pebble", "river", "sparrow", "tulip", "willow"];
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as usize);
    for i in 0.. {
        let n = seed.wrapping_add(i * 7919);
        let name = format!("{}-{}", ADJECTIVES[n % ADJECTIVES.len()], NOUNS[(n / ADJECTIVES.len()) % NOUNS.len()]);
        let name = if i < 144 { name } else { format!("{name}-{i}") };
        if !taken(&name) {
            return name;
        }
    }
    unreachable!()
}

/// Play the system alert sound.
fn bell() {
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSBeep();
    }
    // SAFETY: NSBeep takes no arguments and is safe to call on the main thread.
    unsafe { NSBeep() }
}

/// `path` resolved against `cwd`, if it names a file inside `cwd`.
fn existing_file_in(cwd: &str, path: &str) -> Option<String> {
    let cwd = std::fs::canonicalize(cwd).ok()?;
    let file = std::fs::canonicalize(cwd.join(path)).ok()?;
    (file.starts_with(&cwd) && file.is_file()).then(|| file.to_string_lossy().into_owned())
}

/// Open a URL in its default app, without waiting for `open`.
fn open_url(url: String) {
    std::thread::spawn(move || {
        let _ = std::process::Command::new("/usr/bin/open").arg(&url).status();
    });
}

fn to_mouse_button(button: MouseButton) -> Option<mouse::Button> {
    match button {
        MouseButton::Left => Some(mouse::Button::Left),
        MouseButton::Middle => Some(mouse::Button::Middle),
        MouseButton::Right => Some(mouse::Button::Right),
        MouseButton::Navigate(_) => None,
    }
}

/// The cwd of a tab whose focused pane is running lazygit.
/// Programs that report `done` are trusted. Ones that only report idle,
/// such as OpenCode, count as done if they worked under the same agent
/// pane titles, which change when the agent starts a new thread.
fn resolve_activity(
    activity: zellij::Activity,
    worked_titles: Option<&Vec<String>>,
    titles: &[&str],
) -> Option<zellij::Activity> {
    match activity {
        zellij::Activity::Idle => worked_titles
            .filter(|w| w.iter().map(String::as_str).eq(titles.iter().copied()))
            .map(|_| zellij::Activity::Done),
        a => Some(a),
    }
}

fn lazygit_dir(tab: &zellij::Tab) -> Option<&str> {
    let pane = tab.focused_pane()?;
    let program = procinfo::program(pane.pane_command.as_deref()?)?;
    matches!(program.as_str(), "lazygit" | "lg").then_some(pane.pane_cwd.as_deref()?)
}

/// Unstaged `(added, removed)` lines in the repo at `dir`.
fn diff_stat(dir: &str) -> Option<(usize, usize)> {
    let out = std::process::Command::new("git").args(["-C", dir, "diff", "--numstat"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut total = (0, 0);
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut cols = line.split('\t');
        // Binary files show "-" and are skipped.
        total.0 += cols.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        total.1 += cols.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
    }
    Some(total)
}

fn tab_presentation(tab: &zellij::Tab) -> procinfo::Presentation {
    let mut look = tab_presentation_of_focus(tab);
    // A suspended tab shows the command it's waiting to run.
    if let Some(command) = tab.panes.iter().find(|p| p.is_suspended()).and_then(|p| p.terminal_command.clone()) {
        look.icon = PLAY_ICON;
        look.name = command.into();
    }
    look
}

fn tab_presentation_of_focus(tab: &zellij::Tab) -> procinfo::Presentation {
    match tab.focused_pane() {
        Some(pane) => pane_presentation(pane),
        None => procinfo::Presentation {
            icon: procinfo::DEFAULT_ICON,
            badge: procinfo::Badge::Gray,
            name: tab.name.clone(),
            detail: None,
        },
    }
}

fn pane_presentation(pane: &zellij::Pane) -> procinfo::Presentation {
    procinfo::present(&procinfo::PaneInfo {
        command: pane.pane_command.as_deref(),
        title: &pane.title,
        cwd: pane.pane_cwd.as_deref(),
    })
}

/// A Nerd Font glyph. gpui won't load the symbols font by name (it has no
/// `m` glyph), so this uses the terminal font, which falls back to it.
fn nerd_icon(icon: &'static str) -> gpui::Div {
    div().flex_none().font(terminal_view::terminal_font()).line_height(gpui::relative(1.0)).relative().top(px(-1.5)).child(icon)
}

/// A Nerd Font glyph on a small rounded coloured square.
fn nerd_badge(icon: &'static str, badge: procinfo::Badge) -> gpui::Div {
    let theme = crate::config::theme();
    div()
        .flex_none()
        .size(px(20.0))
        .rounded(px(5.0))
        .bg(rgb(theme.badge_bg(badge)))
        .text_color(rgb(theme.badge_fg))
        .text_size(px(12.0))
        .flex()
        .items_center()
        .justify_center()
        .child(nerd_icon(icon))
}

/// The hover label on icon buttons, with the command's keyboard shortcut.
struct Tooltip {
    label: SharedString,
    shortcut: Option<String>,
    /// From where gpui puts the tooltip (just below and right of the
    /// mouse) to the point centred under (or over) the button.
    offset: Point<Pixels>,
    /// Whether the tooltip sits above the button rather than below it.
    above: bool,
}

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::config::theme();
        // gpui places the tooltip's top-left corner at the mouse. This
        // zero-size point is moved to the button's bottom (or top) centre
        // and the tooltip centred on it, hanging below it or standing on it.
        div().child(
            div()
                .absolute()
                .left(self.offset.x)
                .top(self.offset.y)
                .size(px(0.0))
                .flex()
                .flex_col()
                .items_center()
                .when(self.above, |d| d.justify_end())
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl_2p5()
                        .pr_1()
                        .py_1()
                        .rounded(px(8.0))
                        .bg(rgb(theme.panel_bg))
                        .border_1()
                        .border_color(rgb(theme.panel_border))
                        .text_color(rgb(theme.tab_text))
                        .text_size(px(12.0))
                        .when(self.shortcut.is_none(), |d| d.pr_2p5())
                        .child(self.label.clone())
                        .children(self.shortcut.clone().map(|s| {
                            div()
                                .px_1()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(rgb(theme.panel_border))
                                .text_color(rgb(theme.muted_text))
                                .text_size(px(11.0))
                                .child(s)
                        })),
                ),
        )
    }
}

trait WithTooltip {
    fn with_tooltip(self, label: impl Into<SharedString>, command: Option<CommandId>) -> Self;
    fn with_tooltip_shortcut(self, label: impl Into<SharedString>, shortcut: Option<String>) -> Self;
    /// `with_tooltip`, but showing the tooltip above the button, for
    /// buttons along the bottom of the window.
    fn with_tooltip_above(self, label: impl Into<SharedString>, command: Option<CommandId>) -> Self;
}

impl WithTooltip for gpui::Stateful<gpui::Div> {
    fn with_tooltip(self, label: impl Into<SharedString>, command: Option<CommandId>) -> Self {
        tooltip(self, label.into(), shortcut_label(command), false)
    }

    fn with_tooltip_shortcut(self, label: impl Into<SharedString>, shortcut: Option<String>) -> Self {
        tooltip(self, label.into(), shortcut, false)
    }

    fn with_tooltip_above(self, label: impl Into<SharedString>, command: Option<CommandId>) -> Self {
        tooltip(self, label.into(), shortcut_label(command), true)
    }
}

fn shortcut_label(command: Option<CommandId>) -> Option<String> {
    command.and_then(|id| commands::COMMANDS.iter().find(|c| c.id == id)?.shortcut.map(|s| s.label()))
}

/// Makes `el` a button named by its tooltip.
fn tooltip(el: gpui::Stateful<gpui::Div>, label: SharedString, shortcut: Option<String>, above: bool) -> gpui::Stateful<gpui::Div> {
    let el = el.role(Role::Button).aria_label(label.clone()).when_some(shortcut.clone(), |d, s| d.aria_keyshortcuts(s));
    plain_tooltip(a11y_focusable(el), label, shortcut, above)
}

/// `tooltip` without making `el` a button for screen readers.
fn plain_tooltip(el: gpui::Stateful<gpui::Div>, label: SharedString, shortcut: Option<String>, above: bool) -> gpui::Stateful<gpui::Div> {
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let measured = bounds.clone();
    el.relative()
        .child(
            gpui::canvas(move |b, _, _| measured.set(b), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
        .tooltip(move |window, cx| {
            let b = bounds.get();
            let mouse = window.mouse_position();
            let anchor = if above { point(b.center().x, b.top() - px(6.0)) } else { point(b.center().x, b.bottom() + px(6.0)) };
            let offset = anchor - mouse - point(px(1.0), px(1.0));
            let (label, shortcut) = (label.clone(), shortcut.clone());
            cx.new(|_| Tooltip { label, shortcut, offset, above }).into()
        })
}

fn icon_button(id: String, label: &'static str, tooltip: impl Into<SharedString>, command: Option<CommandId>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .with_tooltip(tooltip, command)
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .rounded_full()
        .text_color(rgb(crate::config::theme().icon))
        .line_height(gpui::relative(1.0))
        .hover(|d| d.bg(rgb(crate::config::theme().button_hover_bg)).text_color(rgb(crate::config::theme().icon_hover)))
        .child(div().relative().top(px(-1.5)).child(label))
}

const SPLIT_RIGHT_ICON: &str = "\u{eb56}";
const SPLIT_DOWN_ICON: &str = "\u{eb57}";
const CLOSE_ICON: &str = "\u{ea76}";
/// nf-md-arrow_expand and nf-md-arrow_collapse.
const ZOOM_ICON: &str = "\u{f0616}";
const RESTORE_ICON: &str = "\u{f0615}";
const SEARCH_ICON: &str = "\u{ea6d}";
const CASE_SENSITIVE_ICON: &str = "\u{eab1}";
const WHOLE_WORD_ICON: &str = "\u{eb7e}";
const ARROW_UP_ICON: &str = "\u{eaa1}";
const ARROW_DOWN_ICON: &str = "\u{ea9a}";
const FIND_BAR_WIDTH: f32 = 340.0;
const FIND_BAR_MARGIN: f32 = 8.0;

fn find_caret() -> gpui::Div {
    div().flex_none().w(px(2.0)).h(px(16.0)).bg(rgb(crate::config::theme().accent))
}
const ADD_ICON: &str = "\u{ea60}";
const CHEVRON_DOWN_ICON: &str = "\u{eab4}";
const CHEVRON_RIGHT_ICON: &str = "\u{eab6}";

/// An `icon_button` showing a Nerd Font glyph.
/// The zoom button's icon and tooltip for a pane that is or isn't zoomed.
fn zoom_look(zoomed: bool) -> (&'static str, &'static str) {
    if zoomed { (RESTORE_ICON, "Restore Pane") } else { (ZOOM_ICON, "Zoom Pane") }
}

fn nerd_icon_button(id: String, icon: &'static str, tooltip: impl Into<SharedString>, command: Option<CommandId>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .with_tooltip(tooltip, command)
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .rounded_full()
        .text_color(rgb(crate::config::theme().icon))
        .hover(|d| d.bg(rgb(crate::config::theme().button_hover_bg)).text_color(rgb(crate::config::theme().icon_hover)))
        .child(nerd_icon(icon))
}

const BLOCKED_ICON: &str = "\u{f46e}";
const QUESTION_ICON: &str = "\u{eb32}";
const FAILED_ICON: &str = "\u{e654}";
const PERMISSION_ICON: &str = "\u{f49c}";
const AUTH_ICON: &str = "\u{f088f}";
const PLAY_ICON: &str = "\u{f04b}";
const PAUSE_ICON: &str = "\u{f04c}";
const DONE_ICON: &str = "\u{f00c}";
const EYE_ICON: &str = "\u{f0208}";
const EYE_PLUS_ICON: &str = "\u{f086c}";
const COMMAND_ICON: &str = "\u{f0633}";
const PLUS_ICON: &str = "\u{f0415}";
const SELECT_MULTIPLE_ICON: &str = "\u{f1281}";
pub const REMOTE_ICON: &str = "\u{f0c60}";
const SIDEBAR_BUTTON_SIZE: f32 = 26.0;

/// A button in the sidebar header. The line height matches the glyph size
/// so the glyph sits at the button's true centre.
fn sidebar_header_button(id: &'static str, icon: &'static str, tooltip: impl Into<SharedString>, command: Option<CommandId>, active: bool, icon_size: f32) -> gpui::Stateful<gpui::Div> {
    sidebar_button(div().id(id).with_tooltip(tooltip, command), icon, active, icon_size)
}

/// A `sidebar_header_button` for the bottom of the sidebar, with its
/// tooltip above it.
/// A button at the bottom of the sidebar, with its tooltip above it.
/// Screen readers see a stand-in instead (see `footer_proxies`), and its
/// bounds are written to `bounds` for that.
fn sidebar_footer_button(id: &'static str, icon: &'static str, tooltip: &'static str, command: CommandId, bounds: Rc<Cell<Bounds<Pixels>>>) -> gpui::Stateful<gpui::Div> {
    let el = plain_tooltip(div().id(id), tooltip.into(), shortcut_label(Some(command)), true)
        .child(gpui::canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full());
    sidebar_button(el, icon, false, 14.0)
}

fn sidebar_button(el: gpui::Stateful<gpui::Div>, icon: &'static str, active: bool, icon_size: f32) -> gpui::Stateful<gpui::Div> {
    let theme = crate::config::theme();
    el.flex()
        .items_center()
        .justify_center()
        .size(px(SIDEBAR_BUTTON_SIZE))
        .rounded_full()
        .text_size(px(icon_size))
        .line_height(px(icon_size))
        .text_color(rgb(if active { theme.icon_hover } else { theme.icon }))
        .when(active, |d| d.bg(gpui::rgba(theme.button_hover_bg << 8 | 0x80)))
        .hover(|d| d.bg(gpui::rgba(theme.button_hover_bg << 8 | 0x80)).text_color(rgb(theme.icon_hover)))
        .child(nerd_icon(icon))
}

/// The button that hides and shows the sidebar, next to the traffic
/// lights: a window outline with a strip down its left side.
/// Whether a screen reader's focus is on the terminal. Keyboard focus
/// stays on the workspace whatever a screen reader is on, and apps aren't
/// told where the VoiceOver cursor is, so Box goes by the focus requests
/// VoiceOver sends as its cursor moves, when keyboard focus follows it.
/// Every element in the accessibility tree takes them, so landing anywhere
/// but the terminal is noticed.
/// It starts true as Box opens with screen readers on the terminal.
static A11Y_ON_TERMINAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn set_a11y_on_terminal(on: bool) {
    A11Y_ON_TERMINAL.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether typing goes to the terminal: always without assistive
/// technology, and otherwise only while its focus is on the terminal.
fn typing_to_terminal(window: &Window) -> bool {
    !window.is_a11y_active() || A11Y_ON_TERMINAL.load(std::sync::atomic::Ordering::Relaxed)
}

/// An element that takes a screen reader's focus off the terminal when it
/// focuses it (see `A11Y_ON_TERMINAL`).
fn a11y_focusable<E: StatefulInteractiveElement>(el: E) -> E {
    el.on_a11y_action(AccessibleAction::Focus, |_, _, _| set_a11y_on_terminal(false))
}

/// Text that screen readers can read and focus, unlike `text!`, which
/// can't take a screen reader's focus off the terminal.
fn a11y_text(id: impl Into<gpui::ElementId>, text: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    a11y_focusable(div().id(id).role(Role::Label).aria_value(text.clone()).child(text))
}

/// A sidebar row, for `Workspace::a11y_row`.
#[derive(Clone, PartialEq)]
enum A11yRow {
    Tab(String, u64),
    Session(String),
}

impl Workspace {
    /// Notes `row` as the one VoiceOver's cursor is on when `el` gets
    /// focus from it, which it sends as the cursor moves when keyboard
    /// focus follows the VoiceOver cursor. `None`, for the terminal, clears
    /// it and sends typing to the terminal again.
    fn track_a11y_row<E: StatefulInteractiveElement>(&self, el: E, row: Option<A11yRow>, cx: &mut Context<Self>) -> E {
        let this = cx.entity().downgrade();
        el.on_a11y_action(AccessibleAction::Focus, move |_, _, cx| {
            set_a11y_on_terminal(row.is_none());
            let _ = this.update(cx, |this, cx| {
                if this.a11y_row != row {
                    this.a11y_row = row.clone();
                    cx.notify();
                }
            });
        })
    }
}

fn sidebar_toggle_label(sidebar_visible: bool) -> &'static str {
    if sidebar_visible { "Hide Sidebar" } else { "Show Sidebar" }
}

/// The sidebar toggle as screen readers see it. The visible toggle is
/// drawn last so it stays on top of the pane title, but it's first on
/// screen, so this stands in for it at the start of the window.
fn sidebar_toggle_proxy(sidebar_visible: bool, cx: &mut Context<Workspace>) -> gpui::Stateful<gpui::Div> {
    let bounds = Bounds::new(point(px(SIDEBAR_TOGGLE_X), px(SIDEBAR_TOGGLE_Y)), size(px(SIDEBAR_TOGGLE_SIZE), px(SIDEBAR_TOGGLE_SIZE)));
    a11y_proxy("sidebar-toggle-a11y", sidebar_toggle_label(sidebar_visible), CommandId::ToggleSidebar, bounds, cx)
}

/// An invisible button over `bounds` that only screen readers see, for a
/// visible button that's out of place in the reading order. Pressing it
/// runs `command`.
fn a11y_proxy(id: &'static str, label: &'static str, command: CommandId, bounds: Bounds<Pixels>, cx: &mut Context<Workspace>) -> gpui::Stateful<gpui::Div> {
    let this = cx.entity().downgrade();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .when_some(shortcut_label(Some(command)), |d, s| d.aria_keyshortcuts(s))
        .absolute()
        .left(bounds.origin.x)
        .top(bounds.origin.y)
        .w(bounds.size.width)
        .h(bounds.size.height)
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
            let _ = this.update(cx, |this, cx| this.run_command(command, cx));
        })
        .map(a11y_focusable)
}

fn sidebar_toggle_button(sidebar_visible: bool) -> gpui::Stateful<gpui::Div> {
    let (idle, hover) = (rgb(crate::config::theme().icon), rgb(crate::config::theme().icon_hover));
    div()
        .id("sidebar-toggle")
        .map(|d| plain_tooltip(d, sidebar_toggle_label(sidebar_visible).into(), shortcut_label(Some(CommandId::ToggleSidebar)), false))
        .group("sidebar-toggle")
        .flex()
        .items_center()
        .justify_center()
        .size(px(SIDEBAR_TOGGLE_SIZE))
        .rounded(px(5.0))
        .hover(|d| d.bg(rgb(crate::config::theme().button_hover_bg)))
        .child(
            div()
                .w(px(16.0))
                .h(px(13.0))
                .rounded(px(3.0))
                .border_1()
                .border_color(idle)
                .group_hover("sidebar-toggle", |d| d.border_color(hover))
                .child(
                    div()
                        .w(px(5.0))
                        .h_full()
                        .border_r_1()
                        .border_color(idle)
                        .group_hover("sidebar-toggle", |d| d.border_color(hover)),
                ),
        )
}

impl Workspace {
    /// The active tab's icon and name, shown in the strip above the terminal.
    /// `at_window_top` makes the strip act as the window's titlebar: drag to
    /// move, double-click for the system titlebar action.
    fn render_pane_title(&self, at_window_top: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let look = match self.debug_tab {
            Some(tab) => Some(procinfo::Presentation {
                icon: tab.icon(),
                badge: tab.badge(),
                name: tab.name().into(),
                detail: Some(debug_view::SESSION.into()),
            }),
            None => self.active_tab().map(|(_, tab)| tab_presentation(tab)),
        };
        let title_label = look.as_ref().map(|l| match &l.detail {
            Some(d) => format!("{} — {d}", l.name),
            None => l.name.to_string(),
        });
        div()
            .id("pane-title")
            .h(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .pl_2()
            .pr_1()
            .when(at_window_top && !self.sidebar_visible, |d| {
                d.pl(px(TITLE_START_WITHOUT_SIDEBAR - PANE_INSET))
            })
            .text_xs()
            .text_color(rgb(crate::config::theme().tab_text))
            .when(at_window_top, |d| {
                d.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging_title = true))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging_title = false))
                    .on_mouse_move(cx.listener(|this, _, window, _| {
                        if this.dragging_title {
                            this.dragging_title = false;
                            window.start_window_move();
                        }
                    }))
                    .on_click(|event: &gpui::ClickEvent, window, _| {
                        if event.click_count() == 2 {
                            window.titlebar_double_click();
                        }
                    })
            })
            .when(self.active_tab().is_some(), |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, e: &MouseDownEvent, _, cx| {
                        this.open_context_menu(
                            e.position,
                            vec![("Rename Pane", Action::RenamePane(None)), ("Close Pane", Action::ClosePane(None))],
                            cx,
                        )
                    }),
                )
            })
            .children(look.map(|look| {
                div()
                    .id("pane-title-name")
                    .when_some(title_label, |d, label| a11y_focusable(d.role(Role::Heading).aria_level(1).aria_label(label)))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(nerd_icon(look.icon).text_size(px(TITLE_ICON_SIZE)))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_1p5()
                            .child(look.name)
                            .children(look.detail.map(|d| div().text_size(px(11.0)).text_color(rgb(crate::config::theme().muted_text)).child(d))),
                    )
            }))
            .when(self.active_tab().is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .child(
                            nerd_icon_button("pane-split-right".into(), SPLIT_RIGHT_ICON, "Split Right", Some(CommandId::SplitRight))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::SplitRight, cx))),
                        )
                        .child(
                            nerd_icon_button("pane-split-down".into(), SPLIT_DOWN_ICON, "Split Down", Some(CommandId::SplitDown))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::SplitDown, cx))),
                        )
                        .when(self.can_zoom(), |d| {
                            let (icon, name) = zoom_look(self.pane_zoomed());
                            d.child(
                                nerd_icon_button("pane-zoom".into(), icon, name, Some(CommandId::ToggleZoom))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::ToggleZoom, cx))),
                            )
                        })
                        .child(
                            nerd_icon_button("pane-close".into(), CLOSE_ICON, "Close Pane", Some(CommandId::CloseTab))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::CloseTab, cx))),
                        ),
                )
            })
    }

    /// A box for each tiled pane, drawn in the zellij frame cells the
    /// terminal leaves unpainted, with the pane's title and close button
    /// in its top frame row. Zellij puts one divider cell between
    /// neighbouring panes, owned by one of them, so boxes are placed from
    /// the content areas and split each divider evenly.
    /// Titles of panes on the top edge act as the window's titlebar.
    /// Grab areas over the gaps between panes for resizing them.
    fn render_pane_handles(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        if self.pane_drag.as_ref().is_some_and(|d| d.released) {
            return vec![];
        }
        self.pane_edges()
            .into_iter()
            .enumerate()
            .map(|(i, edge)| {
                let mut h = edge.handle;
                if let Some(drag) = &self.pane_drag
                    && drag.edge.axis == edge.axis
                    && drag.edge.cell == edge.cell
                    && drag.edge.before == edge.before
                {
                    match edge.axis {
                        EdgeAxis::Vertical => h.origin.x += drag.delta,
                        EdgeAxis::Horizontal => h.origin.y += drag.delta,
                    }
                }
                div()
                    .id(SharedString::from(format!("pane-edge-{i}")))
                    .absolute()
                    .left(h.origin.x)
                    .top(h.origin.y)
                    .w(h.size.width)
                    .h(h.size.height)
                    .map(|d| match edge.axis {
                        EdgeAxis::Vertical => d.cursor_col_resize(),
                        EdgeAxis::Horizontal => d.cursor_row_resize(),
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.start_pane_drag(edge.clone(), e.position, cx);
                        }),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_pane_chrome(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let can_zoom = self.can_zoom();
        self.pane_levels()
            .into_iter()
            .filter(|(p, _)| p.has_frame())
            .filter_map(|(pane, _)| Some((pane, self.pane_box(pane.id)?)))
            .map(|(pane, bounds)| {
                let pane_id = pane.id;
                let qualified = pane.qualified_id();
                let menu_qualified = qualified.clone();
                let at_window_top = pane.pane_y == 0;
                let look = pane_presentation(pane);
                let title_height = px(PANE_TITLE_HEIGHT);
                let left = self.pane_boxes.targets.get(&pane.id).map_or(bounds.origin.x, |b| b.origin.x);
                let under_controls = at_window_top && pane.pane_x == 0 && !self.sidebar_visible;
                let pane_name = look.name.to_string();
                let title = div()
                    .id(SharedString::from(format!("pane-title-{pane_id}")))
                    .h(title_height)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl_2()
                    .pr_0p5()
                    .when(under_controls, |d| d.pl(px(TITLE_START_WITHOUT_SIDEBAR - PANE_INSET) - left))
                    .text_xs()
                    .text_color(rgb(if pane.is_focused { crate::config::theme().tab_text_bright } else { crate::config::theme().tab_text }))
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            window.focus(&this.focus, cx);
                            this.dispatch(Action::FocusPane(pane_id), cx);
                            this.dragging_title = at_window_top;
                        }),
                    )
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging_title = false))
                    .on_mouse_move(cx.listener(|this, _, window, _| {
                        if this.dragging_title {
                            this.dragging_title = false;
                            window.start_window_move();
                        }
                    }))
                    .when(at_window_top, |d| {
                        d.on_click(|event: &gpui::ClickEvent, window, _| {
                            if event.click_count() == 2 {
                                window.titlebar_double_click();
                            }
                        })
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.dispatch(Action::FocusPane(pane_id), cx);
                            this.open_context_menu(
                                e.position,
                                vec![("Rename Pane", Action::RenamePane(Some(pane_id))), ("Close Pane", Action::ClosePane(Some(menu_qualified.clone())))],
                                cx,
                            )
                        }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pane-title-name-{pane_id}")))
                            .role(Role::Heading).map(a11y_focusable)
                            .aria_level(1)
                            .aria_label(match &look.detail {
                                Some(d) => format!("{} — {d}", look.name),
                                None => look.name.to_string(),
                            })
                            .when(pane.is_focused, |d| d.aria_description("focused"))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(nerd_icon(look.icon).text_size(px(TITLE_ICON_SIZE)))
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap_1p5()
                                    .overflow_hidden()
                                    .child(look.name)
                                    .children(look.detail.map(|d| div().text_size(px(11.0)).text_color(rgb(crate::config::theme().muted_text)).child(d))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(!pane.is_focused, |d| {
                                d.invisible().group_hover(SharedString::from(format!("pane-box-{pane_id}")), |s| s.visible())
                            })
                            .child(
                                nerd_icon_button(format!("pane-split-right-{pane_id}"), SPLIT_RIGHT_ICON, "Split Right", pane.is_focused.then_some(CommandId::SplitRight))
                                    .aria_label(format!("Split {pane_name} Right"))
                                    .flex_none()
                                    .size(title_height.min(px(20.0)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.dispatch(Action::SplitPane { pane: Some(pane_id), direction: "right" }, cx);
                                    })),
                            )
                            .child(
                                nerd_icon_button(format!("pane-split-down-{pane_id}"), SPLIT_DOWN_ICON, "Split Down", pane.is_focused.then_some(CommandId::SplitDown))
                                    .aria_label(format!("Split {pane_name} Down"))
                                    .flex_none()
                                    .size(title_height.min(px(20.0)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.dispatch(Action::SplitPane { pane: Some(pane_id), direction: "down" }, cx);
                                    })),
                            )
                            .when(can_zoom, |d| {
                                let (icon, name) = zoom_look(pane.is_fullscreen);
                                d.child(
                                    nerd_icon_button(format!("pane-zoom-{pane_id}"), icon, name, pane.is_focused.then_some(CommandId::ToggleZoom))
                                        .aria_label(format!("{name}: {pane_name}"))
                                        .flex_none()
                                        .size(title_height.min(px(20.0)))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.dispatch(Action::ToggleZoom(Some(pane_id)), cx);
                                        })),
                                )
                            })
                            .child(
                                nerd_icon_button(format!("pane-close-{pane_id}"), CLOSE_ICON, "Close Pane", pane.is_focused.then_some(CommandId::CloseTab))
                                    .aria_label(format!("Close Pane {pane_name}"))
                                    .flex_none()
                                    .size(title_height.min(px(20.0)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.dispatch(Action::ClosePane(Some(qualified.clone())), cx);
                                    })),
                            ),
                    );
                let dim = self.pane_dim(pane.is_focused);
                div()
                    .group(SharedString::from(format!("pane-box-{pane_id}")))
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .child(
                        div()
                            .size_full()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .bg(rgb(crate::config::theme().pane_bg))
                            .rounded(px(PANE_CHROME_RADIUS))
                            .border_1()
                            .border_color(rgb(if pane.is_focused { crate::config::theme().focused_pane_border } else { crate::config::theme().pane_border }))
                            .child(title),
                    )
                    .when(dim > 0.0, |d| {
                        d.child(div().absolute().inset_0().rounded(px(PANE_CHROME_RADIUS)).bg(gpui::Hsla::from(rgb(crate::config::theme().pane_dim_color)).opacity(dim)))
                    })
                    .into_any_element()
            })
            .collect()
    }

    /// The find bar, in the top right corner of the pane it's searching.
    fn render_find(&self, chrome: bool, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let find = self.find.as_ref()?;
        let theme = crate::config::theme();
        let width = px(FIND_BAR_WIDTH);
        let pane = find.pane.filter(|_| chrome).and_then(|id| self.pane_box(id));
        let toggle = |id: &str, icon: &'static str, label: &str, shortcut: &str, on: bool| {
            nerd_icon_button(id.into(), icon, "", None)
                .with_tooltip_shortcut(label.to_string(), Some(shortcut.to_string()))
                .aria_toggled(if on { Toggled::True } else { Toggled::False })
                .flex_none()
                .size(px(22.0))
                .rounded(px(4.0))
                .when(on, |d| d.bg(rgb(theme.panel_selected_bg)).text_color(rgb(theme.accent)))
        };
        let input = div()
            .id("find-input")
            .role(Role::SearchInput)
            .aria_label("Find in pane")
            .aria_value(find.query.clone())
            .when(self.palette.is_none() && self.closing_palette.is_none(), |d| d.aria_active_descendant())
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_sm()
            .map(|d| {
                if find.query.is_empty() {
                    d.child(find_caret()).child(div().text_color(rgb(theme.muted_text)).child("Find in pane"))
                } else {
                    let text = div().text_color(rgb(theme.tab_text_bright)).child(find.query.clone());
                    if find.all_selected {
                        d.child(text.bg(rgb(theme.panel_selected_bg)))
                    } else {
                        d.child(text).child(find_caret())
                    }
                }
            });
        let bar = div()
            .id("find-bar")
            .role(Role::Search)
            .aria_label("Find")
            .absolute()
            .map(|d| match pane {
                Some(b) => d
                    .left(b.origin.x + b.size.width - width - px(FIND_BAR_MARGIN))
                    .top(b.origin.y + px(PANE_TITLE_HEIGHT + FIND_BAR_MARGIN)),
                None => d.right(px(FIND_BAR_MARGIN)).top(px(FIND_BAR_MARGIN)),
            })
            .w(width)
            .h(px(34.0))
            .pl_2()
            .pr_1()
            .flex()
            .items_center()
            .gap_0p5()
            .bg(rgb(theme.panel_bg))
            .border_1()
            .border_color(rgb(theme.focused_pane_border))
            .rounded(px(PANE_CHROME_RADIUS))
            .shadow_lg()
            .occlude()
            .cursor_text()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(nerd_icon(SEARCH_ICON).mr_1p5().text_color(rgb(theme.icon)))
            .child(input)
            .child(
                toggle("find-case", CASE_SENSITIVE_ICON, "Match Case", "⌥⌘C", find.case_sensitive).on_click(cx.listener(
                    |this, _, _, cx| this.dispatch(Action::ToggleFindCase, cx),
                )),
            )
            .child(
                toggle("find-word", WHOLE_WORD_ICON, "Match Whole Word", "⌥⌘W", find.whole_word).on_click(cx.listener(
                    |this, _, _, cx| this.dispatch(Action::ToggleFindWord, cx),
                )),
            )
            .child(
                nerd_icon_button("find-older".into(), ARROW_UP_ICON, "Older Match", Some(CommandId::FindNext))
                    .flex_none()
                    .size(px(22.0))
                    .on_click(cx.listener(|this, _, _, cx| this.dispatch(Action::FindNext, cx))),
            )
            .child(
                nerd_icon_button("find-newer".into(), ARROW_DOWN_ICON, "Newer Match", Some(CommandId::FindPrevious))
                    .flex_none()
                    .size(px(22.0))
                    .on_click(cx.listener(|this, _, _, cx| this.dispatch(Action::FindPrevious, cx))),
            )
            .child(
                nerd_icon_button("find-close".into(), CLOSE_ICON, "Close", None)
                    .with_tooltip_shortcut("Close", Some("⎋".into()))
                    .flex_none()
                    .size(px(22.0))
                    .on_click(cx.listener(|this, _, _, cx| this.dispatch(Action::CloseFind, cx))),
            );
        Some(bar.into_any_element())
    }

    /// The open palette over a full-window backdrop that closes it on click.
    fn render_palette(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let closing = self.palette.is_none();
        let palette = self.palette.as_ref().or(self.closing_palette.as_ref())?;
        let openness = self.palette_openness();
        let (hover_this, click_this, delete_this) = (cx.entity().downgrade(), cx.entity().downgrade(), cx.entity().downgrade());
        let (icon, name) = palette.header();
        let close_command = if palette.menu.is_some() { CommandId::Settings } else { CommandId::CommandPalette };
        let title = div()
                .h(px(PANE_TITLE_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .pl_2()
                .pr_0p5()
                .text_xs()
                .text_color(rgb(crate::config::theme().tab_text_bright))
                .child(div().flex().items_center().gap_1p5().child(nerd_icon(icon).top(px(0.5))).child(name))
                .child(
                    nerd_icon_button("palette-close".into(), CLOSE_ICON, "Close", Some(close_command))
                        .flex_none()
                        .size(px(20.0))
                        .on_click(cx.listener(|this, _, _, cx| this.dispatch(Action::ClosePalette, cx))),
                )
                .into_any_element();
        let panel = palette::render(
            palette,
            title,
            (openness < 1.0).then(|| {
                // Unfolds from just the title down to the full height.
                let full = self.palette_height.get().max(PANE_TITLE_HEIGHT);
                PANE_TITLE_HEIGHT + (full - PANE_TITLE_HEIGHT) * openness + 2.0
            }),
            self.palette_height.clone(),
            move |i, _, cx| {
                let _ = hover_this.update(cx, |this, cx| {
                    if let Some(p) = &mut this.palette
                        && p.selected != i
                    {
                        p.selected = i;
                        cx.notify();
                    }
                });
            },
            move |i, _, cx| {
                let _ = click_this.update(cx, |this, cx| this.run_palette_item(i, cx));
            },
            move |i, _, cx| {
                let _ = delete_this.update(cx, |this, cx| {
                    if let Some(outcome) = this.palette.as_ref().map(|p| p.delete(i)) {
                        this.apply_palette_outcome(outcome, cx);
                    }
                });
            },
        );
        Some(
            div()
                .id("palette-backdrop")
                .absolute()
                .inset_0()
                .when(!closing, |d| {
                    d.occlude().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.dispatch(Action::ClosePalette, cx)),
                    )
                })
                .flex()
                .justify_center()
                .items_start()
                .pt(px(80.0))
                .opacity(openness)
                .child(panel),
        )
    }
}

impl Workspace {
    /// Window-space bounds of the terminal cell under the cursor.
    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let (term, g) = (self.active_terminal()?, self.term_geometry.get()?);
        let (row, col) = term.cursor_position();
        let offset = self
            .pane_regions()
            .and_then(|rs| rs.into_iter().find(|r| r.rect.contains(col, row)))
            .map_or(px(0.0), |r| r.offset_y);
        Some(Bounds::new(
            gpui::point(g.origin.x + g.cell_width * col as f32, g.origin.y + g.line_height * row as f32 + offset),
            size(g.cell_width, g.line_height),
        ))
    }

    /// In-progress composition, drawn over the cursor cell.
    fn render_marked_text(&self) -> Option<impl IntoElement> {
        let text = self.marked_text.as_ref()?;
        let at = self.cursor_bounds()?;
        Some(
            div()
                .absolute()
                .left(at.origin.x)
                .top(at.origin.y)
                .h(at.size.height)
                .flex()
                .items_center()
                .bg(rgb(crate::config::theme().pane_bg))
                .border_b_1()
                .border_color(rgb(crate::config::theme().tab_text_bright))
                .font_family(crate::config::get().font_family)
                .text_size(px(self.font_size()))
                .text_color(rgb(crate::config::theme().tab_text_bright))
                .child(text.clone()),
        )
    }
}

/// macOS text input for the terminal. The terminal has no editable text
/// buffer, so ranges are mostly meaningless: committed text is written
/// straight to the program, and only the marked (composing) text is kept.
impl EntityInputHandler for Workspace {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let len = self.marked_text.as_ref().map_or(0, |t| t.encode_utf16().count());
        Some(UTF16Selection { range: len..len, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        self.marked_text.as_ref().map(|t| 0..t.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_text = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        if !typing_to_terminal(window) {
            return;
        }
        if let Some(term) = self.active_terminal() {
            term.write(text.as_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where macOS puts the accent picker and IME candidate window.
        self.cursor_bounds()
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The sidebar, as a view of its own so GPUI can reuse its last frame
/// (see `AnyView::cached`) when only the terminal changed. It re-renders
/// whenever the workspace is notified.
struct SidebarView {
    workspace: gpui::WeakEntity<Workspace>,
}

impl Render for SidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.workspace
            .update(cx, |ws, cx| ws.render_sidebar(cx).into_any_element())
            .unwrap_or_else(|_| div().into_any_element())
    }
}

/// The terminal and the chrome drawn over it, as a view of its own so
/// terminal output can redraw it by notifying it rather than the
/// workspace, which would re-render the sidebar too.
struct TerminalPane {
    workspace: gpui::WeakEntity<Workspace>,
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.workspace.upgrade() {
            Some(ws) => ws.update(cx, |ws, cx| ws.render_main(window, cx)),
            None => div().into_any_element(),
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(p) = &mut self.palette
            && p.menu == Some(palette::Menu::Picker(palette::Setting::Font))
            && p.fonts.is_empty()
        {
            if self.fonts.is_empty() {
                self.fonts = palette::monospace_fonts(window);
            }
            p.set_fonts(self.fonts.clone());
        }
        self.sync_preview();
        if self.palette.is_some() || self.find.is_some() {
            // These take screen readers' focus, and give it back to the
            // terminal when they close.
            set_a11y_on_terminal(true);
        }
        self.update_palette_fade(window);
        if self.palette_fade.is_some() {
            self.terminal_pane.update(cx, |_, cx| cx.notify());
        }
        // Shown in Mission Control and the Window menu; the titlebar itself
        // is hidden.
        let title = match &self.title {
            Some(t) if !t.is_empty() => format!("{t} — box"),
            _ => "box".into(),
        };
        window.set_window_title(&title);
        self.refresh_after_resize(cx);
        let openness = self.sidebar_openness();
        if self.tab_drag.is_some() && !cx.has_active_drag() {
            self.cancel_tab_drag();
        }
        if self.tab_shifting() {
            window.request_animation_frame();
        } else {
            self.tab_shifts.retain(|_, (_, to, _)| *to != 0.0);
        }
        if self.tab_entering() {
            window.request_animation_frame();
        } else {
            self.tab_entrances.clear();
            self.session_entrances.clear();
        }
        self.note_departures();
        self.note_focus();
        self.reveal_focused_tab();
        if self.reveal_focus {
            window.request_animation_frame();
        }
        self.check_find_target(cx);
        if self.focus_slide.is_some() {
            window.request_animation_frame();
        }
        if let Some((start, _)) = self.badge_slide {
            if start.elapsed() < BADGE_SLIDE {
                window.request_animation_frame();
            } else {
                self.badge_slide = None;
            }
        }
        if !self.departed_sessions.is_empty() || !self.departed_tabs.is_empty() {
            window.request_animation_frame();
        }
        let sliding = match self.sidebar_slide {
            Some((start, _)) if start.elapsed() < SIDEBAR_SLIDE => {
                window.request_animation_frame();
                true
            }
            _ => {
                self.sidebar_slide = None;
                false
            }
        };
        let chrome = self.has_pane_frames();
        let main = gpui::AnyView::from(self.terminal_pane.clone()).into_any_element();
        let sidebar_view = gpui::AnyView::from(self.sidebar_view.clone());

        div()
            .id("workspace")
            .track_focus(&self.focus)
            .role(Role::Group).map(a11y_focusable)
            .aria_label("Box")
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, window, cx| {
                this.update_hovered_link(window.mouse_position(), &e.modifiers, cx);
                let m = &e.modifiers;
                let held = m.platform && !m.shift && !m.alt && !m.control;
                if held != this.cmd_down {
                    this.cmd_down = held;
                    this.cmd_press += 1;
                    if held {
                        let press = this.cmd_press;
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(BADGE_DELAY).await;
                            let _ = this.update(cx, |this, cx| {
                                if this.cmd_press == press && this.cmd_down {
                                    this.set_cmd_held(true);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    } else if this.cmd_held {
                        this.set_cmd_held(false);
                        cx.notify();
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.run_command(CommandId::Paste, cx)))
            .on_action(cx.listener(|this, _: &ClearScreen, _, cx| this.run_command(CommandId::ClearScreen, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| this.run_command(CommandId::Settings, cx)))
            .on_action(cx.listener(|this, _: &IncreaseFontSize, _, cx| this.run_command(CommandId::IncreaseFontSize, cx)))
            .on_action(cx.listener(|this, _: &DecreaseFontSize, _, cx| this.run_command(CommandId::DecreaseFontSize, cx)))
            .on_action(cx.listener(|this, _: &ResetFontSize, _, cx| this.run_command(CommandId::ResetFontSize, cx)))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, _, cx| {
                this.run_command(CommandId::CommandPalette, cx)
            }))
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .flex()
            .size_full()
            .bg(rgb(crate::config::theme().window_bg))
            .font_family(".SystemUIFont")
            .relative()
            .overflow_hidden()
            .when(self.resizing_sidebar, |el| el.cursor_col_resize())
            .when_some(self.pane_drag.as_ref().filter(|d| !d.released).map(|d| d.edge.axis), |el, axis| match axis {
                EdgeAxis::Vertical => el.cursor_col_resize(),
                EdgeAxis::Horizontal => el.cursor_row_resize(),
            })
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.pane_drag.is_some() {
                    this.drag_pane_edge(event.position, cx);
                }
                if this.resizing_sidebar {
                    let x = f32::from(event.position.x);
                    this.sidebar_width = x.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drop_pane_edge(cx);
                    if this.resizing_sidebar {
                        this.dispatch(Action::ResizeSidebar(this.sidebar_width), cx);
                    }
                }),
            )
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.drop_pane_edge(cx)))
            .child(sidebar_toggle_proxy(self.sidebar_visible, cx))
            .when(openness > 0.0, |d| {
                // Cached: frames caused only by terminal output reuse the
                // sidebar's last layout and paint. Not while assistive
                // technology is connected, since a reused view drops out
                // of the accessibility tree.
                let style = gpui::StyleRefinement::default().w(px(self.sidebar_width)).h_full().flex_none();
                let sidebar = if window.is_a11y_active() {
                    div().w(px(self.sidebar_width)).h_full().flex_none().child(sidebar_view).into_any_element()
                } else {
                    sidebar_view.cached(style).into_any_element()
                };
                if sliding {
                    // Slide the sidebar out past the window edge rather than
                    // squashing it.
                    let shown = self.sidebar_width * openness;
                    d.child(
                        div()
                            .w(px(shown))
                            .h_full()
                            .flex_none()
                            .overflow_hidden()
                            .child(div().h_full().ml(px(shown - self.sidebar_width)).child(sidebar)),
                    )
                } else {
                    d.child(sidebar)
                }
            })
            .child(
                div()
                    // While sliding, the panes keep the size they'll end up
                    // at and move along beside the sidebar, so the terminal
                    // resizes once instead of on every frame.
                    .map(|d| {
                        if sliding {
                            let sidebar = if self.sidebar_visible { self.sidebar_width } else { 0.0 };
                            d.flex_none().w(window.viewport_size().width - px(sidebar))
                        } else {
                            d.flex_1()
                        }
                    })
                    .h_full()
                    .py(px(PANE_INSET))
                    .pr(px(PANE_INSET))
                    .when(!self.sidebar_visible, |d| d.pl(px(PANE_INSET)))
                    .child(if chrome {
                        // Each pane draws its own box.
                        div().size_full().child(main)
                    } else {
                        div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .bg(rgb(crate::config::theme().pane_bg))
                            .rounded(px(PANE_RADIUS))
                            .border_1()
                            .border_color(rgb(crate::config::theme().focused_pane_border))
                            .overflow_hidden()
                            .child(self.render_pane_title(true, cx))
                            .child(div().flex_1().min_h_0().child(main))
                    }),
            )
            .child(
                sidebar_toggle_button(self.sidebar_visible)
                    .absolute()
                    .left(px(SIDEBAR_TOGGLE_X))
                    .top(px(SIDEBAR_TOGGLE_Y))
                    // Over a pane title when the sidebar is hidden, which
                    // would otherwise start a window drag.
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| this.run_command(CommandId::ToggleSidebar, cx))),
            )
            .when(self.sidebar_visible, |d| {
                d.child(a11y_proxy("sidebar-new-session-a11y", "New Session", CommandId::NewSession, self.footer_bounds[0].get(), cx))
                    .child(a11y_proxy("sidebar-new-remote-a11y", "New Remote Session", CommandId::NewRemoteSession, self.footer_bounds[1].get(), cx))
            })
            .children(self.render_marked_text())
            .children(self.render_palette(cx))
            .children(self.context_menu.as_ref().map(|menu| {
                let this = cx.entity().downgrade();
                context_menu::render(menu, move |action, _, cx| {
                    let _ = this.update(cx, |this, cx| match action {
                        Some(action) => {
                            this.context_menu = None;
                            this.dispatch(action, cx);
                        }
                        None => this.dispatch(Action::CloseContextMenu, cx),
                    });
                })
            }))
    }
}

/// Something the user asked Box to do, for the debug log.
fn box_action(session: Option<&str>, what: &str) {
    zellij::debug::event("box-action", session, what);
}

/// The macOS menu bar and its standard shortcuts.
fn install_menus(cx: &mut App) {
    cx.on_action(|_: &About, cx| {
        box_action(None, "About");
        about::open(cx)
    });
    cx.on_action(|_: &Quit, cx| {
        box_action(None, "Quit");
        cx.quit()
    });
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("cmd-k", ClearScreen, None),
        KeyBinding::new("cmd-shift-p", OpenCommandPalette, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-=", IncreaseFontSize, None),
        KeyBinding::new("cmd-+", IncreaseFontSize, None),
        KeyBinding::new("cmd-shift-=", IncreaseFontSize, None),
        KeyBinding::new("cmd--", DecreaseFontSize, None),
        KeyBinding::new("cmd-0", ResetFontSize, None),
    ]);
    cx.set_menus(vec![
        Menu {
            name: "Box".into(),
            items: vec![
                MenuItem::action("About Box", About),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Box", Hide),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                MenuItem::separator(),
                MenuItem::action("Quit Box", Quit),
            ],
            disabled: false,
        },
        Menu { name: "Edit".into(), items: vec![MenuItem::action("Paste", Paste), MenuItem::action("Clear Terminal", ClearScreen)], disabled: false },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Command Palette", OpenCommandPalette),
                MenuItem::separator(),
                MenuItem::action("Bigger", IncreaseFontSize),
                MenuItem::action("Smaller", DecreaseFontSize),
                MenuItem::action("Actual Size", ResetFontSize),
            ],
            disabled: false,
        },
        Menu {
            name: "Window".into(),
            items: vec![MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)],
            disabled: false,
        },
    ]);
    // Closing the main window quits rather than leaving a windowless
    // process with attached zellij clients running.
    cx.on_window_closed(|cx, _| {
        if !cx.windows().iter().any(|w| w.downcast::<Workspace>().is_some()) {
            cx.quit();
        }
    })
    .detach();
}

/// Box's zellij plugin: in the bundle's resources, or where
/// `plugin/` builds it when running from the repo.
fn plugin_path() -> Option<std::path::PathBuf> {
    let bundled = std::env::current_exe().ok()?.parent()?.parent()?.join("Resources/box-events.wasm");
    let built = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugin/target/wasm32-wasip1/release/box-events.wasm");
    [bundled, built].into_iter().find(|p| p.exists())
}

fn appearance_mode(appearance: gpui::WindowAppearance) -> config::Mode {
    match appearance {
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => config::Mode::Light,
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => config::Mode::Dark,
    }
}

fn main() {
    env::fix_launch_environment();
    config::load();
    gpui_platform::application().run(|cx: &mut App| {
        config::set_mode(appearance_mode(cx.window_appearance()));
        install_menus(cx);
        if let Err(e) = fonts::register(SYMBOLS_FONT) {
            eprintln!("couldn't load the embedded symbols font: {e}");
        }
        let displays: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
        let window_bounds = match window_state::load().map(|s| s.bounds) {
            Some(saved @ (WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b))) => {
                if window_state::visible_on(b, &displays) {
                    saved
                } else {
                    WindowBounds::Windowed(Bounds::centered(None, b.size, cx))
                }
            }
            None => WindowBounds::Windowed(Bounds::centered(None, size(px(1200.0), px(800.0)), cx)),
        };
        cx.open_window(
                WindowOptions {
                    window_bounds: Some(window_bounds),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Box".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(gpui::point(px(TRAFFIC_LIGHTS_X), px(TRAFFIC_LIGHTS_Y))),
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    let view = cx.new(|cx| Workspace::new(window, cx));
                    window.focus(&view.focus_handle(cx), cx);
                    view
                },
            )
            .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::{arrived_tab_ids, available_projects, landing_index, resolve_activity, project_session_name};
    use zellij::Activity;

    #[test]
    fn idle_agents_are_done_only_after_working_in_the_same_thread() {
        let worked = vec!["OC | Fix the build".to_string()];
        assert_eq!(resolve_activity(Activity::Idle, None, &["OpenCode"]), None);
        assert_eq!(resolve_activity(Activity::Idle, Some(&worked), &["OC | Fix the build"]), Some(Activity::Done));
        assert_eq!(resolve_activity(Activity::Idle, Some(&worked), &["OpenCode"]), None);
        assert_eq!(resolve_activity(Activity::Done, None, &["x"]), Some(Activity::Done));
        assert_eq!(resolve_activity(Activity::Working, None, &["x"]), Some(Activity::Working));
    }

    #[test]
    fn project_sessions_are_named_after_the_project() {
        assert_eq!(project_session_name("dotfiles", |_| false), "dotfiles");
        assert_eq!(project_session_name("dotfiles", |n| n == "dotfiles" || n == "dotfiles-2"), "dotfiles-3");
        assert_eq!(project_session_name("my project", |_| false), "my-project");
        assert_eq!(project_session_name("-x", |_| false), "x");
    }

    #[test]
    fn running_sessions_hide_their_projects() {
        let t = |name: &str| zellij::Project { name: name.into(), path: name.into() };
        let left = available_projects(vec![t("box"), t("dotfiles"), t("my notes")], |n| n == "box" || n == "my-notes");
        assert_eq!(left, vec![t("dotfiles")]);
    }

    #[test]
    fn tabs_make_room_for_the_dragged_one() {
        let order = |from, to| -> Vec<usize> { (0..4).map(|i| landing_index(i, from, to)).collect() };
        assert_eq!(order(0, 2), vec![2, 0, 1, 3]);
        assert_eq!(order(3, 1), vec![0, 2, 3, 1]);
        assert_eq!(order(1, 1), vec![0, 1, 2, 3]);
    }

    #[test]
    fn departed_rows_fade_where_they_were() {
        let gone = |index, item| super::Departed { index, item, since: std::time::Instant::now(), height: None };
        let rows = ["a", "c"];
        let departed = [gone(3, "d"), gone(1, "b")];
        let out: Vec<_> = super::with_departed(rows.iter(), &departed).into_iter().map(|(r, _)| *r).collect();
        assert_eq!(out, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn only_tabs_that_werent_listed_before_arrive() {
        let s = |name: &str, ids: &[u64]| (name.to_string(), ids.to_vec());
        assert!(arrived_tab_ids(&[], &[s("a", &[1, 2])]).is_empty());
        let old = [s("a", &[1])];
        let new = [s("a", &[1, 2]), s("b", &[5, 6])];
        assert_eq!(
            arrived_tab_ids(&old, &new),
            vec![("a".into(), 2), ("b".into(), 5), ("b".into(), 6)],
        );
    }
}
