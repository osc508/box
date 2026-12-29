//! Accessibility trees from programs that speak OSC 508, the Semantic
//! Tree Protocol (see the `osc508` crate).
//!
//! While a program's tree is on screen it's grafted under the terminal,
//! with the program's focus as the terminal's active descendant, so
//! VoiceOver reads its lists, buttons and text rather than its cells.
//! Trees only arrive in the terminal's own output, so programs in zellij
//! panes need a zellij that speaks the protocol (the OSC 508 zellij),
//! which sends one tree composed from its panes.
//!
//! While a text field filters a list, the focus stays in the field so that
//! VoiceOver echoes what's typed, and the field's `active` names the current
//! item (§7.10). AccessKit would move the focus to that item, so Box
//! announces it instead.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use accesskit::{Action, ActionData, Invalid, NodeId, Role, TextPosition, TextSelection, Toggled};
use osc508::session::{Accepts, Request};
use osc508::tree::{Checked, Live, Node, Presentation, Tree};
use terminal::Terminal;

/// Whether to ask for trees with no assistive technology attached, for
/// testing programs: `BOX_OSC508_DEMAND=always`.
pub fn always_wanted() -> bool {
    static ALWAYS: OnceLock<bool> = OnceLock::new();
    *ALWAYS.get_or_init(|| std::env::var("BOX_OSC508_DEMAND").is_ok_and(|v| v == "always"))
}

/// The tree to show for the terminal, and where to send its actions.
#[derive(Clone)]
pub struct Program {
    /// Where actions go. None only in tests.
    terminal: Option<Arc<Terminal>>,
    pub tree: Arc<Tree>,
    accepts: Accepts,
    /// Keeps node ids apart from other surfaces'.
    key: u64,
    /// The live regions not to announce. See `Settled`.
    settled: HashSet<u32>,
    /// What live regions said before, if it's too early for something new.
    held: HashMap<u32, Option<String>>,
}

/// Keeps a program's last tree for a moment after it's gone. Programs take
/// their tree away before they clear the screen, and VoiceOver would read
/// what they had drawn.
#[derive(Default)]
pub struct Lingering {
    last: Option<(String, Program)>,
    ended: Option<Instant>,
    /// Whether someone waits for it to go.
    waiting: bool,
}

impl Lingering {
    const TIME: Duration = Duration::from_millis(300);

    /// The program to show in a session, given the one it has now.
    pub fn keep(&mut self, session: &str, program: Option<Program>, now: Instant) -> Option<Program> {
        if let Some(program) = program {
            *self = Self { last: Some((session.to_string(), program.clone())), ..Default::default() };
            return Some(program);
        }
        let ended = *self.ended.get_or_insert(now);
        if now.saturating_duration_since(ended) >= Self::TIME || self.last.as_ref().is_some_and(|(s, _)| s != session) {
            self.last = None;
        }
        self.last.as_ref().map(|(_, program)| program.clone())
    }

    /// How long until a tree that's gone is no longer shown, once for each.
    pub fn goes_in(&mut self, now: Instant) -> Option<Duration> {
        let ended = self.ended.filter(|_| self.last.is_some() && !self.waiting)?;
        self.waiting = true;
        Some((ended + Self::TIME).saturating_duration_since(now) + Duration::from_millis(5))
    }
}

/// Where cells are drawn, in device pixels: the pane's top left corner and
/// a cell's size, with the pane's size and cursor row in cells.
#[derive(Clone, Copy)]
pub struct Cells {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub cols: i32,
    pub rows: i32,
    pub cursor_row: i32,
}

/// An action on a grafted node.
#[derive(Clone, Copy)]
pub enum Target {
    /// Send it to the program.
    Program,
    /// VoiceOver's cursor landed on the node, so typing should go to the
    /// terminal. The program isn't told: exploring changes nothing (§11.2).
    TerminalFocus,
}

impl Program {
    pub fn in_band(term: &Arc<Terminal>) -> Option<Self> {
        let (tree, accepts) = term.semantic_tree()?;
        Some(Self { terminal: Some(term.clone()), tree, accepts, key: hash(Arc::as_ptr(term) as usize), settled: HashSet::new(), held: HashMap::new() })
    }

    /// Whether the tree stands in for the terminal's text.
    pub fn replaces_cells(&self) -> bool {
        self.tree.presentation == Presentation::Replace
    }

    /// Whether the terminal is only what's around the program's interface,
    /// not text of its own. VoiceOver stays in a text area when the focus
    /// moves to something new inside it. And to AccessKit, the text of a text
    /// area is that of every field in it: when one of several is empty,
    /// AccessKit looks for the start of its line forever, and Box hangs.
    pub fn is_container(&self) -> bool {
        self.replaces_cells() || self.tree.nodes.values().any(|n| has_lines(n))
    }

    /// A node that gets another role is a different control (§7.2), so it's a
    /// new node to AccessKit too. AccessKit doesn't tell the platform about a
    /// changed role, and the focus would seem to stay where it was.
    fn node_id(&self, id: u32) -> NodeId {
        NodeId(hash((self.key, id, self.tree.nodes.get(&id).map(|n| n.role.as_str()))))
    }

    fn line_id(&self, id: u32, line: usize) -> NodeId {
        NodeId(hash((self.node_id(id).0, "line", line)))
    }

    /// The platform actions a node gets. Standard ones the program lists
    /// but can't be sent are left out, as are `focus`, which VoiceOver
    /// asks for just by exploring, and `dismiss`, which AccessKit lacks.
    fn node_actions(&self, node: &Node) -> Vec<Action> {
        const STANDARD: [Action; 9] = [
            Action::Click,
            Action::Expand,
            Action::Collapse,
            Action::Increment,
            Action::Decrement,
            Action::ScrollIntoView,
            Action::ScrollUp,
            Action::ScrollDown,
            Action::ShowContextMenu,
        ];
        let mut actions = vec![];
        if self.accepts.numeric {
            actions.extend(STANDARD.into_iter().filter(|a| standard_name(*a).is_some_and(|n| node.accepts(n))));
            if !node.custom_actions.is_empty() {
                actions.push(Action::CustomAction);
            }
        }
        if self.accepts.text {
            if node.accepts("set_value") {
                actions.push(Action::SetValue);
            }
            if node.accepts("set_selection") {
                actions.push(Action::SetTextSelection);
            }
        }
        actions
    }

    /// Every action to listen for.
    pub fn actions(&self) -> Vec<(NodeId, u32, Action, Target)> {
        self.tree
            .nodes
            .values()
            .flat_map(|node| {
                let id = self.node_id(node.id);
                self.node_actions(node)
                    .into_iter()
                    .map(move |a| (id, node.id, a, Target::Program))
                    .chain([(id, node.id, Action::Focus, Target::TerminalFocus)])
            })
            .collect()
    }

    /// Sends an action VoiceOver asked for to the program.
    pub fn act(&self, node: u32, action: Action, data: Option<&ActionData>) {
        let Some(request) = self.request(node, action, data) else { return };
        if let Some(term) = &self.terminal {
            term.semantic_action(node, request);
        }
    }

    fn request(&self, node: u32, action: Action, data: Option<&ActionData>) -> Option<Request> {
        Some(match (action, data) {
            (Action::SetValue, Some(ActionData::Value(v))) => Request::SetValue(v.to_string()),
            (Action::SetValue, Some(ActionData::NumericValue(n))) => Request::SetNumber(*n),
            (Action::CustomAction, Some(ActionData::CustomAction(id))) => Request::Custom((*id).try_into().ok()?),
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(s))) => {
                let value = self.tree.nodes.get(&node)?.value.as_deref()?;
                let offset = |p: TextPosition| {
                    let line = (0..lines(value).len()).find(|i| self.line_id(node, *i) == p.node)?;
                    Some(lines(value)[..line].iter().map(|l| l.chars().count()).sum::<usize>() + p.character_index)
                };
                Request::SetSelection { anchor: offset(s.anchor)?, focus: offset(s.focus)? }
            }
            (action, _) => Request::Standard(standard_name(action)?),
        })
    }

    /// Adds the tree under the terminal, the element `builder` is building.
    pub fn graft(&self, builder: &mut gpui::A11ySubtreeBuilder, cells: Option<Cells>) {
        for (id, node) in self.build(cells) {
            if id == self.node_id(self.tree.root) {
                builder.push_child(id, node);
            } else {
                builder.push_descendant(id, node);
            }
        }
        if self.is_container() {
            builder.parent_node().set_role(Role::Group);
        }
        builder.set_active_descendant(self.node_id(self.tree.shown_focus(&self.tree.shown())));
    }

    fn build(&self, cells: Option<Cells>) -> Vec<(NodeId, accesskit::Node)> {
        let mut built = vec![];
        let shown = self.tree.shown();
        let inner = self.inside_text();
        for wire in self.tree.nodes.values() {
            let mut node = self.translate(wire, cells);
            // One that's hidden is ignored, and so is any but the focus's own
            // (§7.10). AccessKit would show it, because it had the focus.
            if let Some(active) = wire.active.filter(|a| wire.id == self.tree.focus && !is_editable(wire) && shown.contains(a)) {
                node.set_active_descendant(self.node_id(active));
            }
            let mut children: Vec<_> = wire.children.iter().map(|c| self.node_id(*c)).collect();
            if let Some(value) = wire.value.as_deref().filter(|_| has_lines(wire) && !inner.contains(&wire.id)) {
                let lines = lines(value);
                for (i, line) in lines.iter().enumerate() {
                    let mut run = accesskit::Node::new(Role::TextRun);
                    run.set_character_lengths(line.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
                    run.set_value(*line);
                    children.push(self.line_id(wire.id, i));
                    built.push((self.line_id(wire.id, i), run));
                }
                if let Some(sel) = wire.sel {
                    let at = |offset| {
                        let (line, character_index) = position(&lines, offset);
                        TextPosition { node: self.line_id(wire.id, line), character_index }
                    };
                    node.set_text_selection(TextSelection { anchor: at(sel.anchor), focus: at(sel.focus) });
                }
            }
            node.set_children(children);
            built.push((self.node_id(wire.id), node));
        }
        built
    }

    /// The nodes inside one that AccessKit reads as text, such as the fields
    /// of a form in a document. They only get a value, not lines, because
    /// AccessKit would take the lines for the outer one's. See
    /// `is_container`.
    fn inside_text(&self) -> HashSet<u32> {
        let mut inside = HashSet::new();
        let holds = |n: &&Arc<Node>| is_text_field(n) || matches!(n.role.as_str(), "text" | "terminal");
        let mut todo: Vec<_> = self.tree.nodes.values().filter(holds).flat_map(|n| &n.children).collect();
        while let Some(id) = todo.pop() {
            if inside.insert(*id) {
                todo.extend(self.tree.nodes.get(id).into_iter().flat_map(|n| &n.children));
            }
        }
        inside
    }

    fn translate(&self, wire: &Node, cells: Option<Cells>) -> accesskit::Node {
        let mut node = accesskit::Node::new(role(wire));
        let live = wire.liveness();
        let mut label = wire.label.clone();
        let mut value = wire.value.clone();
        // AccessKit reads static text, and announces live regions, from
        // the value alone.
        if value.is_none() && (wire.role == "text" || live != Live::Off) {
            value = label.take();
        }
        if let Some(before) = self.held.get(&wire.id) {
            value = before.clone();
        }
        if wire.id == self.tree.root {
            // Says whose interface this is (§11.1, §12.2).
            let name = &self.tree.name;
            label = Some(match label {
                Some(l) if l != *name => format!("{name}, {l}"),
                _ => name.clone(),
            });
        }
        let mut description = wire.description.clone().filter(|d| !d.is_empty());
        if matches!(wire.role.as_str(), "menuitem" | "menuitemcheckbox" | "menuitemradio") && label.is_some() {
            // VoiceOver takes a second to read the description of a menu item,
            // which is often the key for it.
            label = label.into_iter().chain(description.take()).reduce(|label, d| format!("{label}, {d}"));
        }
        if let Some(v) = label {
            node.set_label(v);
        }
        if let Some(v) = description {
            node.set_description(v);
        }
        if let Some(v) = value {
            node.set_value(v);
        }
        if let Some(v) = &wire.placeholder {
            node.set_placeholder(v.clone());
        }
        if let Some(v) = &wire.lang {
            node.set_language(v.clone());
        }
        node.add_action(Action::Focus);
        for action in self.node_actions(wire) {
            node.add_action(action);
        }
        if !wire.custom_actions.is_empty() && self.accepts.numeric {
            node.set_custom_actions(
                wire.custom_actions.iter().map(|a| accesskit::CustomAction { id: a.id.into(), description: a.label.as_str().into() }).collect::<Vec<_>>(),
            );
        }
        if let Some(v) = wire.selected {
            node.set_selected(v);
        }
        if let Some(v) = wire.expanded {
            node.set_expanded(v);
        }
        if let Some(v) = wire.checked {
            node.set_toggled(match v {
                Checked::True => Toggled::True,
                Checked::False => Toggled::False,
                Checked::Mixed => Toggled::Mixed,
            });
        } else if let Some(v) = wire.pressed {
            node.set_toggled(v.into());
        }
        for (on, set) in [
            (wire.busy, accesskit::Node::set_busy as fn(&mut accesskit::Node)),
            (wire.disabled, accesskit::Node::set_disabled),
            (wire.hidden, accesskit::Node::set_hidden),
            (wire.required, accesskit::Node::set_required),
            (wire.multiselectable, accesskit::Node::set_multiselectable),
            (wire.readonly, accesskit::Node::set_read_only),
        ] {
            if on {
                set(&mut node);
            }
        }
        if wire.invalid {
            node.set_invalid(Invalid::True);
        }
        for (value, set) in [
            (wire.num, accesskit::Node::set_numeric_value as fn(&mut accesskit::Node, f64)),
            (wire.min, accesskit::Node::set_min_numeric_value),
            (wire.max, accesskit::Node::set_max_numeric_value),
            (wire.step, accesskit::Node::set_numeric_value_step),
        ] {
            if let Some(v) = value {
                set(&mut node, v);
            }
        }
        for (value, set) in [
            (wire.pos, accesskit::Node::set_position_in_set as fn(&mut accesskit::Node, usize)),
            (wire.size, accesskit::Node::set_size_of_set),
            (wire.level, accesskit::Node::set_level),
            (wire.rows, accesskit::Node::set_row_count),
            (wire.cols, accesskit::Node::set_column_count),
            (wire.row, accesskit::Node::set_row_index),
            (wire.col, accesskit::Node::set_column_index),
        ] {
            if let Some(v) = value {
                set(&mut node, v);
            }
        }
        match live {
            _ if self.settled.contains(&wire.id) => {}
            Live::Off => {}
            Live::Polite => node.set_live(accesskit::Live::Polite),
            Live::Assertive => node.set_live(accesskit::Live::Assertive),
        }
        // Relationships to nodes that don't exist are dropped.
        let known = |ids: &[u32]| -> Vec<NodeId> {
            ids.iter().filter(|i| self.tree.nodes.contains_key(i)).map(|i| self.node_id(*i)).collect()
        };
        for (ids, set) in [
            (&wire.labelled_by, accesskit::Node::set_labelled_by as fn(&mut accesskit::Node, Vec<NodeId>)),
            (&wire.described_by, accesskit::Node::set_described_by),
            (&wire.controls, accesskit::Node::set_controls),
        ] {
            let ids = known(ids);
            if !ids.is_empty() {
                set(&mut node, ids);
            }
        }
        if let Some(bounds) = cells.and_then(|c| self.bounds(wire, c)) {
            node.set_bounds(bounds);
        }
        node
    }

    /// A node's cells as a rectangle in the window, cut off at the pane's
    /// edges.
    fn bounds(&self, wire: &Node, cells: Cells) -> Option<accesskit::Rect> {
        let [col, row, cols, rows] = wire.bounds?.map(i64::from);
        let top = match self.tree.region {
            Some(region) => i64::from(cells.cursor_row) - i64::try_from(region.above()).ok()?,
            None => 0,
        };
        let clip = |start: i64, len: i64, max: i32| (start.clamp(0, max.into()), start.saturating_add(len).clamp(0, max.into()));
        let (x0, x1) = clip(col, cols, cells.cols);
        let (y0, y1) = clip(top.saturating_add(row), rows, cells.rows);
        (x0 < x1 && y0 < y1).then(|| accesskit::Rect {
            x0: cells.x + x0 as f64 * cells.width,
            y0: cells.y + y0 as f64 * cells.height,
            x1: cells.x + x1 as f64 * cells.width,
            y1: cells.y + y1 as f64 * cells.height,
        })
    }
}

fn hash(value: impl Hash) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    ("osc508", value).hash(&mut hasher);
    hasher.finish()
}

fn standard_name(action: Action) -> Option<&'static str> {
    Some(match action {
        Action::Click => "click",
        Action::Expand => "expand",
        Action::Collapse => "collapse",
        Action::Increment => "increment",
        Action::Decrement => "decrement",
        Action::ScrollIntoView => "scroll_into_view",
        Action::ScrollUp => "scroll_up",
        Action::ScrollDown => "scroll_down",
        Action::ShowContextMenu => "show_context_menu",
        _ => return None,
    })
}

/// What to announce when the user moves through the items of the text field
/// they're in, such as search results. Nothing while they type: that would
/// talk over the echo.
pub fn moved_to(before: &Tree, after: &Tree) -> Option<String> {
    let (old, new) = (before.nodes.get(&before.focus)?, after.nodes.get(&after.focus)?);
    if old.id != new.id || !is_editable(new) || old.value != new.value || old.active == new.active {
        return None;
    }
    let shown = after.shown();
    let item = after.nodes.get(&new.active?).filter(|n| shown.contains(&n.id) && shown.contains(&new.id))?;
    let position = item.pos.zip(item.size).map(|(pos, size)| format!("{pos} of {size}"));
    let said: Vec<_> = item.label.iter().chain(&item.value).chain(&item.description).cloned().chain(position).collect();
    (!said.is_empty()).then(|| said.join(", "))
}

/// What a screen reader says about a node, apart from its state.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Text {
    role: String,
    name: String,
    value: Option<String>,
    description: Option<String>,
    /// The description and position.
    help: Option<String>,
}

impl Text {
    /// One that everything about a node is news to.
    fn nothing(role: &str) -> Self {
        Self { role: role.into(), name: String::new(), value: None, description: None, help: None }
    }
}

/// What the nodes that the user is at say: the focused one, and the current
/// item of a text field. Live regions are announced anyway.
fn texts_at_user(tree: &Tree) -> BTreeMap<u32, Text> {
    let focus = focus_path(tree);
    let shown = tree.shown();
    let field = focus.first().filter(|n| n.id == tree.focus && is_editable(n));
    let item = field.and_then(|n| n.active).filter(|a| shown.contains(a)).map(|a| path_to(tree, a));
    let mut found = BTreeMap::new();
    for path in [Some(focus), item].into_iter().flatten() {
        let Some(node) = path.first().filter(|_| path.iter().all(|n| n.liveness() == Live::Off)) else { continue };
        let has_value = !is_editable(node) && !node.protected && node.num.is_none();
        found.insert(
            node.id,
            Text {
                role: node.role.clone(),
                name: name(tree, node),
                value: node.value.clone().filter(|_| has_value),
                description: node.description.clone(),
                help: help(node),
            },
        );
    }
    found
}

/// Decides when to say that a node the user is at has a new name (§11.2). It
/// stays the same node, so nothing makes the platform read it again, and
/// VoiceOver keeps quiet about a changed title.
#[derive(Default)]
pub struct Renames {
    /// The program that the texts are from.
    program: Option<u64>,
    known: BTreeMap<u32, Text>,
    said_at: Option<Instant>,
    due: Option<Instant>,
    /// The text field the user was in last, and what was in it.
    field: Option<(u32, String)>,
    /// Its current item: the id, role and name.
    item: Option<(u32, String, String)>,
    /// When the field's text last changed, and when another item last became
    /// current.
    typed_at: Option<Instant>,
    suggested_at: Option<Instant>,
    /// Whether the latest tree has another item because of what was typed.
    suggests: bool,
    /// Whether that item waits for the user to stop typing.
    waits_for_pause: bool,
    /// The suggestion that was said last, and when VoiceOver may be done with
    /// it. Never, if it was dropped before it was said.
    suggestion: Option<(String, Option<Instant>)>,
}

impl Renames {
    /// How long typing has to stop before a suggestion is said, or the echo of
    /// the next letter cuts it off.
    const PAUSE: Duration = Duration::from_millis(250);
    /// Roughly how long a character takes to say. Nothing tells when VoiceOver
    /// is done.
    const TIME_PER_CHARACTER: Duration = Duration::from_millis(50);

    /// Lets VoiceOver begin on a focused node first, as with dialogs, and
    /// lets an update that comes in parts arrive.
    const DELAY: Duration = Duration::from_millis(150);
    /// The least time between two, after a key press and without one. Names
    /// that change by themselves, such as a percentage, would never stop
    /// talking.
    const GAP_AFTER_KEY: Duration = Duration::from_millis(500);
    const GAP: Duration = Duration::from_secs(5);

    /// Takes the tree on screen, and returns how long to wait before calling
    /// `say`, if there's something new to wait for.
    pub fn update(&mut self, program: Option<&Program>, now: Instant, since_key: Duration) -> Option<Duration> {
        let key = program.map(|p| p.key);
        if key != self.program {
            *self = Self { program: key, ..Default::default() };
        }
        let texts = program.map(|p| texts_at_user(&p.tree)).unwrap_or_default();
        self.follow_typing(program, &texts, now, since_key);
        if !self.known.keys().any(|id| texts.contains_key(id)) {
            // The user went elsewhere, so what was said before is over.
            self.said_at = None;
        }
        // The platform reads a node when the user gets to it.
        self.known = texts
            .iter()
            .map(|(id, text)| (*id, self.known.get(id).filter(|old| old.role == text.role).unwrap_or(text).clone()))
            .collect();
        if texts.iter().all(|(id, text)| self.known[id].name == text.name) {
            return None;
        }
        let gap_ends = self.said_at.map(|at| {
            let key_since = since_key < now.saturating_duration_since(at);
            match key_since {
                true if self.waits_for_pause => at,
                true => at + Self::GAP_AFTER_KEY,
                false => at + Self::GAP,
            }
        });
        let due = (now + Self::DELAY).max(gap_ends.unwrap_or(now));
        // A key press can bring it forward, and then the later call does
        // nothing.
        if self.due.is_some_and(|d| d <= due) {
            return None;
        }
        self.due = Some(due);
        Some(due - now)
    }

    /// Notices when the user types and another item becomes current. It's said
    /// like the same item with a new name, once they pause. Programs can update
    /// the items after the field, even after the next key, so what counts is
    /// whether the last key changed the text or came right after one that did.
    /// The arrow keys don't change it, or they fill in the item itself.
    fn follow_typing(&mut self, program: Option<&Program>, texts: &BTreeMap<u32, Text>, now: Instant, since_key: Duration) {
        self.suggests = false;
        let field = program.and_then(|p| {
            let node = p.tree.nodes.get(&p.tree.focus).filter(|n| is_editable(n))?;
            p.tree.shown().contains(&node.id).then_some((&*p.tree, &**node))
        });
        let Some((tree, field)) = field else {
            (self.item, self.waits_for_pause) = (None, false);
            return;
        };
        let value = field.value.clone().unwrap_or_default();
        let old = self.field.replace((field.id, value.clone())).filter(|(id, _)| *id == field.id);
        let edited = old.is_some_and(|(_, old)| old != value);
        if edited {
            self.typed_at = Some(now);
        }
        let item = current_item(tree, field).map(|n| (n.id, n.role.clone(), name(tree, n)));
        let old = std::mem::replace(&mut self.item, item);
        let Some((id, role, name)) = &self.item else {
            self.waits_for_pause = false;
            return;
        };
        let is_new = !old.as_ref().is_some_and(|(old, was, _)| old == id && was == role);
        let is_renamed = !is_new && old.as_ref().is_some_and(|(.., old)| old != name);
        if is_new || is_renamed {
            self.suggested_at = Some(now);
        }
        let is_typing = self.typed_at.is_some_and(|at| now.saturating_duration_since(at) <= since_key.max(Self::PAUSE));
        let Some(text) = texts.get(id).filter(|text| is_typing && value != text.name && !text.name.is_empty()) else {
            // Another key made it current, so it doesn't have to wait.
            self.waits_for_pause &= !(is_new || is_renamed);
            return;
        };
        if is_new {
            let before = old.and_then(|(old, ..)| self.known.get(&old));
            let is_same = before.is_some_and(|b| (&b.name, &b.value, &b.description) == (&text.name, &text.value, &text.description));
            self.known.insert(*id, if is_same { text.clone() } else { Text::nothing(role) });
        }
        // It's said again if it was still being said when the user typed.
        let is_cut_off = edited && self.suggestion.as_ref().is_some_and(|(said, until)| *said == text.name && until.is_none_or(|t| now < t));
        if is_cut_off {
            self.known.insert(*id, Text::nothing(role));
        }
        self.waits_for_pause |= is_new || is_renamed || is_cut_off;
        self.suggests = is_new;
    }

    /// Whether the latest tree has another current item because of what the
    /// user typed, which `say` takes care of.
    pub fn suggests(&self) -> bool {
        self.suggests
    }

    /// Something else says the field's current item now.
    pub fn said_item(&mut self, program: Option<&Program>, now: Instant) {
        let Some((id, ..)) = &self.item else { return };
        let Some(text) = program.and_then(|p| texts_at_user(&p.tree).remove(id)) else { return };
        self.known.insert(*id, text.clone());
        self.starts_saying(&text, now);
    }

    fn starts_saying(&mut self, text: &Text, now: Instant) {
        let parts = [Some(&text.name), text.value.as_ref(), text.help.as_ref()];
        let length = parts.into_iter().flatten().map(|t| t.chars().count()).sum::<usize>();
        self.suggestion = Some((text.name.clone(), Some(now + Self::TIME_PER_CHARACTER * length as u32)));
    }

    /// Whether to wait before calling `say` after all, because the user still
    /// types, and for how long.
    pub fn hold(&mut self, program: Option<&Program>, now: Instant, since_key: Duration) -> Option<Duration> {
        let program = program.filter(|p| Some(p.key) == self.program)?;
        self.due.filter(|due| *due <= now)?;
        let id = self.item.as_ref()?.0;
        let text = texts_at_user(&program.tree).remove(&id)?;
        self.known.get(&id).filter(|old| old.role == text.role && old.name != text.name)?;
        if !std::mem::take(&mut self.waits_for_pause) {
            self.starts_saying(&text, now);
            return None;
        }
        if let Some(left) = Self::PAUSE.checked_sub(since_key).filter(|left| !left.is_zero()) {
            self.waits_for_pause = true;
            self.due = Some(now + left);
            return Some(left);
        }
        // A key that neither changed the text nor the item, such as Return,
        // means that the user is done with it.
        let before_key = |at: Option<Instant>| at.is_none_or(|at| now.saturating_duration_since(at) > since_key);
        if before_key(self.typed_at) && before_key(self.suggested_at) {
            self.suggestion = Some((text.name.clone(), None));
            self.known.insert(id, text);
        } else {
            self.starts_saying(&text, now);
        }
        None
    }

    /// What to say, given what the tree says by now.
    pub fn say(&mut self, program: Option<&Program>, now: Instant) -> Option<String> {
        let program = program.filter(|p| Some(p.key) == self.program)?;
        self.due.take_if(|due| *due <= now)?;
        let mut said = vec![];
        for (id, text) in texts_at_user(&program.tree) {
            let Some(old) = self.known.get_mut(&id).filter(|old| old.role == text.role && old.name != text.name) else { continue };
            // The name, and what else is new along with it.
            let value = text.value.iter().filter(|_| text.value != old.value);
            let help = text.help.iter().filter(|_| text.help != old.help);
            said.extend([&text.name].into_iter().chain(value).chain(help).filter(|t| !t.is_empty()).cloned());
            *old = text;
        }
        if said.is_empty() {
            return None;
        }
        self.said_at = Some(now);
        Some(said.join(", "))
    }
}

/// The node that's reported as focused, and those around it up to the root.
fn focus_path(tree: &Tree) -> Vec<&Node> {
    let shown = tree.shown();
    let mut id = tree.shown_focus(&shown);
    if id == tree.focus
        && let Some(node) = tree.nodes.get(&id).filter(|n| !is_editable(n))
    {
        id = node.active.filter(|a| shown.contains(a)).unwrap_or(id);
    }
    path_to(tree, id)
}

/// A node, and those around it up to the root.
fn path_to(tree: &Tree, mut id: u32) -> Vec<&Node> {
    let mut path: Vec<&Node> = tree.nodes.get(&id).map(|n| &**n).into_iter().collect();
    while id != tree.root {
        let Some(parent) = tree.nodes.values().find(|n| n.children.contains(&id)) else { break };
        path.push(parent);
        id = parent.id;
    }
    path
}

fn is_dialog(node: &Node) -> bool {
    matches!(node.role.as_str(), "dialog" | "alertdialog")
}

/// The dialog that the focus moved into, if it did (§11.2). Nothing says so by
/// itself, only that the focus is on one of its buttons. If the dialog has the
/// focus itself, that says it.
fn entered_dialog(before: Option<&Tree>, after: &Tree) -> Option<u32> {
    let path = focus_path(after);
    let dialog = path.iter().position(|n| is_dialog(n)).filter(|i| *i > 0).map(|i| path[i])?;
    let was_in = before.is_some_and(|t| focus_path(t).iter().any(|n| n.id == dialog.id && n.role == dialog.role));
    (!was_in).then_some(dialog.id)
}

/// What to say about a dialog the focus moved into, if it's still in there.
/// Browsers have VoiceOver say the same, in the same order.
fn introduce_dialog(tree: &Tree, id: u32) -> Option<String> {
    let dialog = focus_path(tree).into_iter().find(|n| is_dialog(n)).filter(|n| n.id == id)?;
    let mut said = vec![name(tree, dialog)];
    if dialog.role == "alertdialog" {
        said.push(dialog.description.clone().unwrap_or_else(|| texts(tree, &dialog.described_by)));
    }
    said.push("dialog".into());
    said.retain(|s| !s.is_empty());
    Some(said.join(", "))
}

/// Whether users think of it as a part of the interface that they can be in, so
/// that its name helps when they get there.
fn is_place(node: &Node) -> bool {
    matches!(
        node.role.as_str(),
        "region" | "group" | "listbox" | "list" | "tree" | "table" | "grid" | "menu" | "toolbar" | "radiogroup"
    )
}

/// Whether it's one of a list, which the focus goes through with the arrow keys.
fn is_item(node: &Node) -> bool {
    matches!(node.role.as_str(), "option" | "treeitem" | "row" | "menuitem" | "menuitemcheckbox" | "menuitemradio")
}

/// The innermost named part of the interface around the focus, such as a panel
/// or a list, and its name. The whole interface doesn't count.
fn place(tree: &Tree) -> Option<(u32, String)> {
    focus_path(tree)
        .into_iter()
        .skip(1)
        .filter(|n| n.id != tree.root && is_place(n))
        .map(|n| (n.id, name(tree, n)))
        .find(|(_, name)| !name.is_empty())
}

/// What to say once the platform has read the node that the focus moved to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrival {
    focus: u32,
    dialog: Option<u32>,
    place: Option<u32>,
    /// Whether to say the field's current item too.
    item: bool,
}

/// Where the focus moved to, if there's something to say about it that the
/// platform doesn't say by itself.
pub fn arrival(before: Option<&Tree>, after: &Tree) -> Option<Arrival> {
    let path = focus_path(after);
    let focus = path.first()?;
    let old = before.map(focus_path).unwrap_or_default();
    let old_focus = old.first();
    if is_dialog(focus) {
        return None;
    }
    let moved = !old_focus.is_some_and(|n| n.id == focus.id && n.role == focus.role);
    let dialog = entered_dialog(before, after).filter(|_| moved);
    let old_place = before.and_then(place);
    let place = place(after)
        .filter(|(id, name)| moved && dialog.is_none() && old_place.as_ref().is_none_or(|(old, was)| old != id && was != name))
        .map(|(id, _)| id);
    // A search has its first result when it opens or soon after, and the focus
    // is in the field. From an item, the focus goes back to the field when the
    // user types, and then the item would talk over the echo.
    let had_item = old_focus.is_some_and(|n| is_item(n) || before.is_some_and(|t| current_item(t, n).is_some()));
    let item = !had_item && current_item(after, focus).is_some();
    (dialog.is_some() || place.is_some() || item).then_some(Arrival { focus: focus.id, dialog, place, item })
}

impl Arrival {
    /// Without the field's current item, if that's said some other way.
    pub fn without_item(self) -> Option<Self> {
        (self.dialog.is_some() || self.place.is_some()).then_some(Self { item: false, ..self })
    }

    /// Whether the field's current item is said too.
    pub fn has_item(&self) -> bool {
        self.item
    }
}

/// What to say about where the focus moved to, if it's still there.
pub fn introduce(tree: &Tree, arrival: Arrival) -> Option<String> {
    let dialog = arrival.dialog.and_then(|id| introduce_dialog(tree, id));
    let place = arrival.place.and_then(|id| place(tree).filter(|(now, _)| *now == id)).map(|(_, name)| name);
    let item = focus_path(tree)
        .first()
        .filter(|n| arrival.item && n.id == arrival.focus)
        .and_then(|n| current_item(tree, n))
        .map(|item| [Some(name(tree, item)), item.value.clone(), help(item)].into_iter().flatten().collect::<Vec<_>>());
    let said: Vec<String> = dialog.into_iter().chain(place).chain(item.into_iter().flatten()).filter(|s| !s.is_empty()).collect();
    (!said.is_empty()).then(|| said.join(", "))
}

/// The item that's current while the user types in a text field.
fn current_item<'a>(tree: &'a Tree, field: &Node) -> Option<&'a Node> {
    let active = field.active.filter(|_| is_editable(field)).filter(|a| tree.shown().contains(a))?;
    tree.nodes.get(&active).map(|n| &**n)
}

/// A node's description and position.
fn help(node: &Node) -> Option<String> {
    let position = node.pos.zip(node.size).map(|(pos, size)| format!("{pos} of {size}"));
    let help = node.description.iter().cloned().chain(position).collect::<Vec<_>>().join(", ");
    (!help.is_empty()).then_some(help)
}

fn name(tree: &Tree, node: &Node) -> String {
    node.label.clone().unwrap_or_else(|| texts(tree, &node.labelled_by))
}

/// How much text a name or description made from other nodes can have, and
/// how many nodes it can be made from.
const MAX_RELATED_TEXT: usize = 4096;
const MAX_RELATED_NODES: usize = 1000;

/// What the nodes that another one refers to say, with everything in them.
/// Every node of a tree can refer to one that holds the whole tree, so this
/// stops at a limit instead of reading all of it for each.
fn texts(tree: &Tree, ids: &[u32]) -> String {
    let mut all = String::new();
    let mut left = MAX_RELATED_NODES;
    let mut todo: Vec<u32> = ids.iter().rev().copied().collect();
    while let Some(id) = todo.pop() {
        if left == 0 || all.len() >= MAX_RELATED_TEXT {
            break;
        }
        left -= 1;
        let Some(node) = tree.nodes.get(&id).filter(|n| !n.hidden) else { continue };
        let value = node.value.iter().filter(|_| !node.protected);
        for part in node.label.iter().chain(value).filter(|t| !t.is_empty()) {
            let mut end = part.len().min(MAX_RELATED_TEXT.saturating_sub(all.len()));
            while !part.is_char_boundary(end) {
                end -= 1;
            }
            if end > 0 {
                if !all.is_empty() {
                    all.push_str(", ");
                }
                all.push_str(&part[..end]);
            }
        }
        todo.extend(node.children.iter().rev());
    }
    all
}

/// The text of a node and what's in it.
fn text(tree: &Tree, id: u32) -> String {
    let Some(node) = tree.nodes.get(&id).filter(|n| !n.hidden) else { return String::new() };
    let value = node.value.iter().filter(|_| !node.protected);
    let own = node.label.iter().chain(value).cloned();
    own.chain(node.children.iter().map(|c| text(tree, *c))).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Whether the user can type in the node.
fn is_editable(node: &Node) -> bool {
    match node.role.as_str() {
        "textbox" | "searchbox" => true,
        "combobox" => (node.value.is_some() || node.sel.is_some()) && !node.readonly,
        _ => false,
    }
}

fn is_text_field(node: &Node) -> bool {
    matches!(node.role.as_str(), "textbox" | "searchbox" | "combobox" | "document")
}

/// Whether the node gets its text as lines AccessKit can move through.
fn has_lines(node: &Node) -> bool {
    is_text_field(node) && node.value.is_some()
}

/// What a live region says.
fn live_text(node: &Node) -> Option<&str> {
    node.value.as_deref().or(node.label.as_deref()).filter(|_| node.liveness() != Live::Off)
}

/// Whether the focused node was checked or unchecked from one tree to the next.
fn ticked(old: &Tree, new: &Tree) -> bool {
    let focus = |t: &Tree| t.nodes.get(&t.focus).map(|n| (n.id, n.role.clone(), n.checked));
    focus(old).zip(focus(new)).is_some_and(|(a, b)| (a.0, &a.1) == (b.0, &b.1) && a.2 != b.2)
}

/// Which live regions AccessKit shouldn't announce, or not yet.
///
/// Those that say what they said when their program came on screen: only
/// changes since are news (§7.4). AccessKit would announce them all, right as
/// the focus moves in, and the focus wouldn't be read.
///
/// And for a moment, those that change as the user ticks an item, which often
/// changes a count too. VoiceOver doesn't say "checked" if the count is
/// announced right away.
#[derive(Default)]
pub struct Settled {
    program: Option<u64>,
    tree: Option<Arc<Tree>>,
    said: HashMap<u32, String>,
    held: HashMap<u32, Option<String>>,
    held_at: Option<Instant>,
}

impl Settled {
    const HOLD: Duration = Duration::from_millis(150);

    /// Call with each tree that's shown, before grafting it. Returns how long
    /// to wait before showing it again, if something is held back.
    pub fn update(&mut self, program: Option<&mut Program>, now: Instant) -> Option<Duration> {
        let Some(program) = program else {
            *self = Self::default();
            return None;
        };
        let nodes = &program.tree.nodes;
        if self.program != Some(program.key) {
            *self = Self { program: Some(program.key), ..Self::default() };
            self.said = nodes.values().filter_map(|n| Some((n.id, live_text(n)?.to_string()))).collect();
        }
        if self.held_at.is_some_and(|at| now >= at + Self::HOLD) {
            self.held.clear();
            self.held_at = None;
        }
        let mut wait = None;
        if let Some(old) = self.tree.replace(program.tree.clone()).filter(|old| ticked(old, &program.tree)) {
            for node in nodes.values().filter(|n| n.liveness() == Live::Polite) {
                let before = old.nodes.get(&node.id).and_then(|n| live_text(n));
                if before != live_text(node) {
                    self.held.entry(node.id).or_insert(before.map(str::to_string));
                }
            }
            if !self.held.is_empty() {
                self.held_at = Some(now);
                wait = Some(Self::HOLD);
            }
        }
        let held = &self.held;
        self.said.retain(|id, said| held.contains_key(id) || nodes.get(id).and_then(|n| live_text(n)) == Some(said));
        program.settled = self.said.keys().copied().collect();
        program.held = self.held.clone();
        wait
    }
}

/// `text` line by line, each with its newline. Always at least one.
fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<_> = text.split_inclusive('\n').collect();
    if lines.is_empty() || text.ends_with('\n') {
        lines.push("");
    }
    lines
}

/// The line and character a code point offset falls on, kept in range.
fn position(lines: &[&str], mut offset: usize) -> (usize, usize) {
    for (i, line) in lines.iter().enumerate() {
        let len = line.chars().count();
        if offset < len || i + 1 == lines.len() {
            return (i, offset.min(len));
        }
        offset -= len;
    }
    (0, 0)
}

/// Roles are ARIA's (§7.6). Anything else is generic.
fn role(node: &Node) -> Role {
    match node.role.as_str() {
        "group" => Role::Group,
        "region" => Role::Region,
        "heading" => Role::Heading,
        "paragraph" => Role::Paragraph,
        "text" => Role::Label,
        "separator" => Role::Splitter,
        "toolbar" => Role::Toolbar,
        "document" => Role::Document,
        "log" => Role::Log,
        "status" => Role::Status,
        "alert" => Role::Alert,
        "timer" => Role::Timer,
        "figure" => Role::Figure,
        "image" => Role::Image,
        "note" => Role::Note,
        "code" => Role::Code,
        "terminal" => Role::Terminal,
        "button" => Role::Button,
        "link" => Role::Link,
        "checkbox" => Role::CheckBox,
        "radio" => Role::RadioButton,
        "radiogroup" => Role::RadioGroup,
        "switch" => Role::Switch,
        "textbox" | "searchbox" if node.protected => Role::PasswordInput,
        "textbox" if node.multiline => Role::MultilineTextInput,
        "textbox" => Role::TextInput,
        "searchbox" => Role::SearchInput,
        "combobox" if is_editable(node) => Role::EditableComboBox,
        "combobox" => Role::ComboBox,
        "slider" => Role::Slider,
        "spinbutton" => Role::SpinButton,
        "progressbar" => Role::ProgressIndicator,
        "meter" => Role::Meter,
        "scrollbar" => Role::ScrollBar,
        "list" => Role::List,
        "listitem" => Role::ListItem,
        "listbox" => Role::ListBox,
        "option" => Role::ListBoxOption,
        "menu" => Role::Menu,
        "menubar" => Role::MenuBar,
        "menuitem" => Role::MenuItem,
        "menuitemcheckbox" => Role::MenuItemCheckBox,
        "menuitemradio" => Role::MenuItemRadio,
        "tablist" => Role::TabList,
        "tab" => Role::Tab,
        "tabpanel" => Role::TabPanel,
        "tree" => Role::Tree,
        "treeitem" => Role::TreeItem,
        "table" => Role::Table,
        "grid" => Role::Grid,
        "row" => Role::Row,
        "rowgroup" => Role::RowGroup,
        "cell" => Role::Cell,
        "gridcell" => Role::GridCell,
        "columnheader" => Role::ColumnHeader,
        "rowheader" => Role::RowHeader,
        "dialog" => Role::Dialog,
        "alertdialog" => Role::AlertDialog,
        "tooltip" => Role::Tooltip,
        _ => Role::GenericContainer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(nodes: &str, accepts: Accepts) -> Program {
        let json = format!(r#"{{"full":true,"seq":1,"root":1,"focus":2,"name":"atuin","region":{{"rows":3}},"nodes":{nodes}}}"#);
        let tree = Tree::apply(None, osc508::tree::Update::parse(json.as_bytes()).unwrap()).unwrap();
        Program { terminal: None, tree: Arc::new(tree), accepts, key: 1, settled: HashSet::new(), held: HashMap::new() }
    }

    fn built(p: &Program, id: u32) -> accesskit::Node {
        p.build(Some(Cells { x: 10.0, y: 20.0, width: 8.0, height: 16.0, cols: 80, rows: 24, cursor_row: 9 }))
            .into_iter()
            .find(|(i, _)| *i == p.node_id(id))
            .unwrap()
            .1
    }

    const BOTH: Accepts = Accepts { numeric: true, text: true };
    const NODES: &str = r#"[
        {"id":1,"role":"group","label":"History","children":[2,3,4]},
        {"id":2,"role":"textbox","multiline":true,"value":"añb\ncd","sel":{"anchor":1,"focus":5},"actions":["focus","set_value","set_selection"],"bounds":[2,1,200,1]},
        {"id":3,"role":"status","label":"3 results"},
        {"id":4,"role":"made-up","actions":["click"],"description":"Runs it","pos":1,"size":3,"labelled_by":[3,99]}]"#;

    #[test]
    fn nodes_become_platform_nodes() {
        let p = program(NODES, BOTH);
        let root = built(&p, 1);
        assert_eq!((root.role(), root.label()), (Role::Group, Some("atuin, History")));
        assert_eq!(root.children(), [p.node_id(2), p.node_id(3), p.node_id(4)]);
        let status = built(&p, 3);
        assert_eq!((status.value(), status.label(), status.live()), (Some("3 results"), None, Some(accesskit::Live::Polite)));
        let other = built(&p, 4);
        assert_eq!((other.role(), other.labelled_by()), (Role::GenericContainer, &[p.node_id(3)][..]));
    }

    #[test]
    fn positions_are_passed_on_apart_from_the_description() {
        let node = built(&program(NODES, BOTH), 4);
        assert_eq!((node.description(), node.position_in_set(), node.size_of_set()), (Some("Runs it"), Some(1), Some(3)));
    }

    #[test]
    fn menu_items_have_their_description_in_the_label() {
        let menu = r#"[{"id":1,"role":"menu","label":"Keys","description":"All of them","children":[2,3]},
            {"id":2,"role":"menuitem","label":"Copy","description":"Control C"},
            {"id":3,"role":"menuitem","label":"Paste"}]"#;
        let p = program(menu, BOTH);
        let (root, copy, paste) = (built(&p, 1), built(&p, 2), built(&p, 3));
        assert_eq!(root.description(), Some("All of them"));
        assert_eq!((copy.label(), copy.description()), (Some("Copy, Control C"), None));
        assert_eq!((paste.label(), paste.description()), (Some("Paste"), None));
    }

    #[test]
    fn inline_bounds_count_back_from_the_cursor_and_stop_at_the_pane() {
        // Three rows ending at row 9 start at row 7; the node is one down.
        let b = built(&program(NODES, BOTH), 2).bounds().unwrap();
        assert_eq!((b.x0, b.y0, b.x1, b.y1), (26.0, 148.0, 650.0, 164.0));
    }

    #[test]
    fn inline_bounds_start_at_the_cursor_row_the_region_names() {
        // Three rows drawn down from the cursor's start at row 9.
        let mut p = program(NODES, BOTH);
        let mut tree = (*p.tree).clone();
        tree.region = Some(osc508::tree::Region { rows: 3, cursor: Some(0) });
        p.tree = Arc::new(tree);
        let b = built(&p, 2).bounds().unwrap();
        assert_eq!((b.y0, b.y1), (20.0 + 10.0 * 16.0, 20.0 + 11.0 * 16.0));
    }

    #[test]
    fn selections_convert_both_ways() {
        let p = program(NODES, BOTH);
        let sel = *built(&p, 2).text_selection().unwrap();
        assert_eq!((sel.anchor.node, sel.anchor.character_index), (p.line_id(2, 0), 1));
        assert_eq!((sel.focus.node, sel.focus.character_index), (p.line_id(2, 1), 1));
        let request = p.request(2, Action::SetTextSelection, Some(&ActionData::SetTextSelection(sel)));
        assert_eq!(request, Some(Request::SetSelection { anchor: 1, focus: 5 }));
    }

    #[test]
    fn only_deliverable_actions_are_offered_and_focus_stays_in_box() {
        let offered = |accepts, id| {
            let mut actions: Vec<_> = program(NODES, accepts).actions().into_iter().filter(|a| a.1 == id && matches!(a.3, Target::Program)).map(|a| a.2).collect();
            actions.sort_by_key(|a| *a as u8);
            actions
        };
        assert_eq!(offered(Accepts::default(), 2), []);
        assert_eq!(offered(Accepts { numeric: true, text: false }, 2), []);
        assert_eq!(offered(BOTH, 2).len(), 2);
        assert_eq!(offered(BOTH, 4), [Action::Click]);
    }

    fn filter(role: &str, value: &str, active: u32) -> Program {
        program(
            &format!(
                r#"[{{"id":1,"role":"group","children":[2,3]}},
                {{"id":2,"role":"{role}","label":"Search","value":"{value}","controls":[3],"active":{active}}},
                {{"id":3,"role":"listbox","children":[4,5]}},
                {{"id":4,"role":"option","label":"cargo build","pos":1,"size":2}},
                {{"id":5,"role":"option","label":"cargo test","pos":2,"size":2}}]"#
            ),
            BOTH,
        )
    }

    #[test]
    fn text_fields_keep_the_focus_from_their_active_item() {
        for role in ["textbox", "searchbox", "combobox"] {
            assert_eq!(built(&filter(role, "cargo", 4), 2).active_descendant(), None, "{role}");
        }
        let p = filter("listbox", "", 4);
        assert_eq!(built(&p, 2).active_descendant(), Some(p.node_id(4)));
    }

    #[test]
    fn nothing_in_a_hidden_node_has_the_focus() {
        let nodes = |hidden| {
            format!(
                r#"[{{"id":1,"role":"group","children":[2,3]}},
                {{"id":2,"role":"listbox","active":5}},
                {{"id":3,"role":"group","children":[4],"hidden":{hidden}}},
                {{"id":4,"role":"group","children":[5]}},
                {{"id":5,"role":"button","label":"Behind"}}]"#
            )
        };
        let focus = |p: &Program| p.tree.shown_focus(&p.tree.shown());
        let on = |hidden, focus| {
            let mut p = program(&nodes(hidden), BOTH);
            let mut tree = (*p.tree).clone();
            tree.focus = focus;
            p.tree = Arc::new(tree);
            p
        };
        let p = on(true, 2);
        assert_eq!((focus(&p), built(&p, 2).active_descendant()), (2, None));
        let p = on(false, 2);
        assert_eq!((focus(&p), built(&p, 2).active_descendant()), (2, Some(p.node_id(5))));
        assert_eq!(focus(&on(true, 5)), 1);
        assert_eq!(focus(&on(false, 5)), 5);
    }

    #[test]
    fn moving_through_a_text_fields_items_is_announced() {
        let said = |a: &Program, b: &Program| moved_to(&a.tree, &b.tree);
        let first = filter("combobox", "cargo", 4);
        assert_eq!(said(&first, &filter("combobox", "cargo", 5)).as_deref(), Some("cargo test, 2 of 2"));
        assert_eq!(said(&first, &first), None);
        assert_eq!(said(&first, &filter("combobox", "cargo t", 5)), None, "typing is echoed instead");
        assert_eq!(said(&first, &filter("combobox", "cargo", 99)), None);
        assert_eq!(said(&filter("listbox", "", 4), &filter("listbox", "", 5)), None, "the focus moves instead");
    }

    #[test]
    fn new_names_are_said_where_the_user_is() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let ms = Duration::from_millis;
        let never = Duration::from_secs(9999);
        let button = |label: &str, fields: &str, focus| {
            let mut p = program(
                &format!(
                    r#"[{{"id":1,"role":"group","children":[2,3]}},
                    {{"id":2,"role":"button","label":"{label}"{fields}}},
                    {{"id":3,"role":"button","label":"Other"}}]"#
                ),
                BOTH,
            );
            let mut tree = (*p.tree).clone();
            tree.focus = focus;
            p.tree = Arc::new(tree);
            p
        };
        let b = |label: &str| button(label, "", 2);

        let mut r = Renames::default();
        assert_eq!(r.update(Some(&b("Pause")), at(0), never), None);
        assert_eq!(r.update(Some(&b("Play")), at(1000), never), Some(ms(150)));
        assert_eq!(r.update(Some(&b("Play")), at(1050), never), None, "already waiting");
        assert_eq!(r.say(Some(&b("Play")), at(1100)), None, "too early");
        assert_eq!(r.say(Some(&b("Play")), at(1150)).as_deref(), Some("Play"));
        assert_eq!(r.say(Some(&b("Play")), at(1150)), None, "only once");
        assert_eq!(r.update(Some(&b("Play")), at(1200), never), None);

        // A name that keeps changing waits, less so after a key press.
        assert_eq!(r.update(Some(&b("1%")), at(1250), never), Some(ms(4900)));
        assert_eq!(r.update(Some(&b("2%")), at(1300), never), None);
        assert_eq!(r.update(Some(&b("3%")), at(1350), ms(10)), Some(ms(300)));
        assert_eq!(r.say(Some(&b("4%")), at(1650)).as_deref(), Some("4%"), "the latest");
        assert_eq!(r.say(Some(&b("4%")), at(6150)), None);

        // Not when it's back before it would be said, or the user has left.
        r.update(Some(&b("Stop")), at(20_000), never);
        r.update(Some(&b("4%")), at(20_050), never);
        assert_eq!(r.say(Some(&b("4%")), at(20_150)), None);
        r.update(Some(&b("Stop")), at(30_000), never);
        assert_eq!(r.update(Some(&button("Stop", "", 3)), at(30_050), never), None);
        assert_eq!(r.say(Some(&button("Stop", "", 3)), at(30_150)), None);
        assert_eq!(r.update(Some(&b("Start")), at(31_000), never), None, "the focus moved there with it");

        // Live regions say it themselves, and another program's nodes are others.
        let live = |label| button(label, r#","live":"polite""#, 2);
        let mut r = Renames::default();
        r.update(Some(&live("Low")), at(0), never);
        assert_eq!(r.update(Some(&live("High")), at(100), never), None);
        r.update(Some(&b("Pause")), at(200), never);
        let mut other = b("Play");
        other.key += 1;
        assert_eq!(r.update(Some(&other), at(300), never), None);

        // A row with another item in it, focused or current.
        for role in ["searchbox", "listbox"] {
            let rows = |label: &str, pos| {
                let mut p = filter(role, "", 4);
                let mut tree = (*p.tree).clone();
                let mut row = (*tree.nodes[&4]).clone();
                (row.label, row.pos) = (Some(label.into()), Some(pos));
                tree.nodes.insert(4, row.into());
                tree.focus = 2;
                p.tree = Arc::new(tree);
                p
            };
            let mut r = Renames::default();
            r.update(Some(&rows("cedar", 1)), at(0), never);
            assert!(r.update(Some(&rows("dune", 2)), at(100), never).is_some(), "{role}");
            assert_eq!(r.say(Some(&rows("dune", 2)), at(250)).as_deref(), Some("dune, 2 of 2"), "{role}");
        }
    }

    /// A user who types in a search field, on a clock of its own.
    struct Search {
        renames: Renames,
        start: Instant,
        /// In milliseconds since the start.
        now: u64,
        key: u64,
        due: Option<u64>,
        program: Option<Program>,
    }

    impl Search {
        fn new() -> Self {
            Self { renames: Renames::default(), start: Instant::now(), now: 100_000, key: 0, due: None, program: None }
        }

        fn at(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }

        fn since_key(&self) -> Duration {
            Duration::from_millis(self.now - self.key)
        }

        /// Presses a key, and shows what it did 20 ms later.
        fn key(&mut self, value: &str, items: &[(u32, &str)], active: u32) {
            self.key = self.now;
            self.wait(20);
            self.show(value, items, active, 2);
        }

        fn show(&mut self, value: &str, items: &[(u32, &str)], active: u32, focus: u32) {
            let ids: Vec<_> = items.iter().map(|(id, _)| id.to_string()).collect();
            let options: String = (items.iter().enumerate())
                .map(|(i, (id, name))| format!(r#",{{"id":{id},"role":"option","label":"{name}","pos":{},"size":{}}}"#, i + 1, items.len()))
                .collect();
            let mut p = program(
                &format!(
                    r#"[{{"id":1,"role":"group","children":[2,3,90]}},{{"id":90,"role":"button","label":"Other"}},
                    {{"id":2,"role":"searchbox","label":"Search","value":"{value}","controls":[3],"active":{active}}},
                    {{"id":3,"role":"listbox","children":[{}]}}{options}]"#,
                    ids.join(",")
                ),
                BOTH,
            );
            let mut tree = (*p.tree).clone();
            tree.focus = focus;
            p.tree = Arc::new(tree);
            let wait = self.renames.update(Some(&p), self.at(self.now), self.since_key());
            self.due = wait.map(|w| self.now + w.as_millis() as u64).or(self.due);
            self.program = Some(p);
        }

        /// Lets time pass, and returns what was said and how many milliseconds
        /// after the last key.
        fn wait(&mut self, ms: u64) -> Vec<String> {
            let end = self.now + ms;
            let mut said = vec![];
            while let Some(due) = self.due.filter(|due| *due <= end) {
                self.now = due;
                let held = self.renames.hold(self.program.as_ref(), self.at(due), self.since_key());
                self.due = held.map(|w| due + w.as_millis() as u64);
                if held.is_none() {
                    said.extend(self.renames.say(self.program.as_ref(), self.at(due)).map(|t| format!("{t} @{}", due - self.key)));
                }
            }
            self.now = end;
            said
        }
    }

    const ALL: &[(u32, &str)] = &[(10, "agents"), (11, "skills"), (12, "stats")];
    const FEW: &[(u32, &str)] = &[(11, "skills"), (12, "stats")];
    const NONE: [String; 0] = [];

    #[test]
    fn a_suggestion_is_said_after_typing() {
        let mut s = Search::new();
        s.key("", ALL, 10);
        s.wait(5000);
        // New ids, and an item that was in the list already.
        s.key("s", &[(20, "skills"), (21, "stats")], 20);
        assert!(s.renames.suggests());
        assert_eq!(s.wait(5000), ["skills, 1 of 2 @250"]);
        s.key("st", &[(21, "stats")], 21);
        assert_eq!(s.wait(5000), ["stats, 1 of 1 @250"]);
        // The same item stays, or gets another id.
        s.key("sta", &[(21, "stats")], 21);
        s.wait(5000);
        s.key("stat", &[(22, "stats")], 22);
        assert_eq!(s.wait(5000), NONE);
        // The arrow keys announce it another way.
        s.key("s", FEW, 11);
        s.wait(5000);
        s.key("s", FEW, 12);
        assert!(!s.renames.suggests());
        assert_eq!(s.wait(5000), NONE);
        s.key("s", &[(11, "skills"), (12, "status")], 12);
        assert_eq!(s.wait(5000), ["status @170"], "a name that's reused");
        // The items can come after the field.
        s.key("", ALL, 10);
        s.wait(5000);
        s.key("s", ALL, 10);
        s.wait(300);
        s.show("s", FEW, 11, 2);
        assert!(s.renames.suggests());
        assert_eq!(s.wait(5000), ["skills, 1 of 2 @470"]);
    }

    #[test]
    fn a_suggestion_waits_until_the_typing_pauses() {
        let mut s = Search::new();
        // A burst that keeps the first suggestion, with new ids or the same.
        for ids in [[20, 21, 22], [30, 30, 30]] {
            s.key("", ALL, 10);
            s.wait(5000);
            for (id, value) in ids.into_iter().zip(["s", "sk", "ski"]) {
                s.key(value, &[(id, "skills")], id);
                assert_eq!(s.wait(120), NONE);
            }
            assert_eq!(s.wait(5000), ["skills, 1 of 1 @250"]);
        }
        // Another one with each letter, and a list that opens on the first.
        s.key("", &[], 99);
        s.wait(5000);
        for (value, name) in [("s", "skills"), ("st", "stats"), ("sta", "status")] {
            s.key(value, &[(40, name)], 40);
            assert_eq!(s.wait(180), NONE);
        }
        assert_eq!(s.wait(5000), ["status, 1 of 1 @250"]);
        // The next letter cuts it off, so it's said again.
        s.key("", ALL, 10);
        s.wait(5000);
        s.key("s", FEW, 11);
        assert_eq!(s.wait(300), ["skills, 1 of 2 @250"]);
        s.key("sk", &[(11, "skills")], 11);
        assert_eq!(s.wait(5000), ["skills, 1 of 1 @250"]);
        // Return, a list that closes and another focus cancel it.
        s.key("", ALL, 10);
        s.wait(5000);
        s.key("s", FEW, 11);
        assert_eq!(s.wait(100), NONE);
        s.key = s.now;
        assert_eq!(s.wait(5000), NONE);
        s.key("sk", &[(11, "skills")], 11);
        assert_eq!(s.wait(5000), ["skills, 1 of 1 @250"], "typing on says it");
        for (items, active, focus) in [(&[][..], 99, 2), (FEW, 11, 90)] {
            s.key("", ALL, 10);
            s.wait(5000);
            s.key("s", FEW, 11);
            assert_eq!(s.wait(100), NONE);
            s.show("s", items, active, focus);
            assert_eq!(s.wait(5000), NONE);
        }
    }

    #[test]
    fn the_last_tree_stays_for_a_moment() {
        let (now, ms) = (Instant::now(), Duration::from_millis);
        let mut lingering = Lingering::default();
        assert!(lingering.keep("a", None, now).is_none(), "there was none");
        assert!(lingering.keep("a", Some(program(NODES, BOTH)), now).is_some());
        assert_eq!(lingering.goes_in(now), None, "it's still there");
        assert!(lingering.keep("a", None, now + ms(1000)).is_some());
        assert_eq!(lingering.goes_in(now + ms(1100)), Some(ms(205)));
        assert_eq!(lingering.goes_in(now + ms(1100)), None, "someone waits already");
        assert!(lingering.keep("a", None, now + ms(1299)).is_some());
        assert!(lingering.keep("a", None, now + ms(1300)).is_none());
        assert!(lingering.keep("a", Some(program(NODES, BOTH)), now).is_some());
        assert!(lingering.keep("b", None, now).is_none(), "it's another session's");
    }

    #[test]
    fn panels_and_first_results_are_introduced() {
        let on = |focus, active| {
            let mut tree = (*program(
                &format!(
                    r#"[{{"id":1,"role":"group","label":"Program","children":[2,3,4]}},
                    {{"id":2,"role":"listbox","label":"Files","children":[5,6]}},
                    {{"id":3,"role":"listbox","label":"Results","children":[7,8]}},
                    {{"id":4,"role":"combobox","label":"Search","value":"","active":{active}}},
                    {{"id":5,"role":"option","label":"a"}},{{"id":6,"role":"option","label":"b"}},
                    {{"id":7,"role":"option","label":"one","pos":1,"size":2}},
                    {{"id":8,"role":"option","label":"two","pos":2,"size":2}}]"#
                ),
                BOTH,
            )
            .tree)
                .clone();
            tree.focus = focus;
            tree
        };
        let said = |a: Option<&Tree>, b: &Tree| arrival(a, b).and_then(|to| introduce(b, to));
        assert_eq!(said(None, &on(5, 7)).as_deref(), Some("Files"));
        assert_eq!(said(Some(&on(5, 7)), &on(6, 7)), None, "it's in the same panel");
        assert_eq!(said(Some(&on(6, 7)), &on(7, 7)).as_deref(), Some("Results"));
        assert_eq!(said(Some(&on(6, 7)), &on(2, 7)), None, "the list says its name itself");
        assert_eq!(said(None, &on(4, 7)).as_deref(), Some("one, 1 of 2"));
        assert_eq!(said(Some(&on(4, 99)), &on(4, 7)).as_deref(), Some("one, 1 of 2"), "it came after the focus");
        assert_eq!(said(Some(&on(4, 7)), &on(4, 8)), None, "the focus was there already");
        assert_eq!(said(Some(&on(8, 8)), &on(4, 8)), None, "the user typed, which is echoed");
        let to = arrival(None, &on(5, 7)).unwrap();
        assert_eq!(introduce(&on(7, 7), to), None, "the focus has left again");
    }

    #[test]
    fn dialogs_are_introduced_when_the_focus_moves_in() {
        let on = |role: &str, fields: &str, focus| {
            let mut tree = (*program(
                &format!(
                    r#"[{{"id":1,"role":"group","children":[2,3]}},
                    {{"id":2,"role":"button","label":"Delete"}},
                    {{"id":3,"role":"{role}","children":[4,5,6],{fields}}},
                    {{"id":4,"role":"text","label":"Three files"}},
                    {{"id":5,"role":"button","label":"Cancel"}},
                    {{"id":6,"role":"dialog","label":"More","children":[7]}},
                    {{"id":7,"role":"button","label":"Help"}}]"#
                ),
                BOTH,
            )
            .tree)
                .clone();
            tree.focus = focus;
            tree
        };
        let named = r#""label":"Really","description":"No way back""#;
        let alert = |focus| on("alertdialog", named, focus);
        let said = |a: &Tree, b: &Tree| entered_dialog(Some(a), b).and_then(|id| introduce_dialog(b, id));
        assert_eq!(said(&alert(2), &alert(5)).as_deref(), Some("Really, No way back, dialog"));
        assert_eq!(entered_dialog(None, &alert(5)), Some(3), "it was there from the start");
        assert_eq!(said(&alert(5), &alert(4)), None, "it's still in there");
        assert_eq!(said(&alert(5), &alert(7)).as_deref(), Some("More, dialog"));
        assert_eq!(said(&alert(7), &alert(5)), None, "it was in there all along");
        assert_eq!(said(&alert(5), &alert(2)), None);
        assert_eq!(said(&alert(2), &alert(3)), None, "the dialog has the focus itself");
        assert_eq!(introduce_dialog(&alert(2), 3), None, "the focus has left again");
        assert_eq!(said(&on("dialog", named, 2), &on("dialog", named, 5)).as_deref(), Some("Really, dialog"));
        let by = r#""labelled_by":[2],"described_by":[4]"#;
        assert_eq!(said(&on("alertdialog", by, 2), &on("alertdialog", by, 5)).as_deref(), Some("Delete, Three files, dialog"));
    }

    #[test]
    fn there_is_a_limit_to_the_text_of_other_nodes() {
        let long = "é".repeat(1500);
        let p = program(
            &format!(
                r#"[{{"id":1,"role":"group","children":[2,5]}},
                {{"id":2,"role":"group","label":"Help","children":[3,4]}},
                {{"id":3,"role":"text","value":"{long}"}},
                {{"id":4,"role":"text","value":"{long}"}},
                {{"id":5,"role":"text","value":"end"}}]"#
            ),
            BOTH,
        );
        let said = texts(&p.tree, &[2, 5]);
        assert!(said.starts_with("Help, éé") && !said.ends_with("end"));
        assert!(said.len() <= MAX_RELATED_TEXT + 2 && said.len() > 4000);
        assert_eq!(texts(&p.tree, &[5, 99, 3]), format!("end, {long}"));
    }

    #[test]
    fn a_node_with_another_role_is_a_new_one() {
        let with = |role: &str, label: &str| {
            let mut p = program(
                &format!(
                    r#"[{{"id":1,"role":"group","children":[2]}},
                    {{"id":2,"role":"{role}","label":"{label}","value":"a"}}]"#
                ),
                BOTH,
            );
            let mut tree = (*p.tree).clone();
            tree.focus = 2;
            p.tree = Arc::new(tree);
            p
        };
        let update = |p: &Program| {
            let mut top = accesskit::Node::new(Role::Window);
            top.set_children([p.node_id(1)]);
            let mut nodes = p.build(None);
            nodes.push((NodeId(0), top));
            accesskit::TreeUpdate {
                nodes,
                tree: Some(accesskit::Tree::new(NodeId(0))),
                tree_id: accesskit::TreeId::ROOT,
                focus: p.node_id(2),
            }
        };
        struct Changes(Vec<(Option<Role>, Option<Role>)>);
        impl accesskit_consumer::TreeChangeHandler for Changes {
            fn node_added(&mut self, _: &accesskit_consumer::Node) {}
            fn node_updated(&mut self, _: &accesskit_consumer::Node, _: &accesskit_consumer::Node) {}
            fn focus_moved(&mut self, old: Option<&accesskit_consumer::Node>, new: Option<&accesskit_consumer::Node>) {
                self.0.push((old.map(|n| n.role()), new.map(|n| n.role())));
            }
            fn node_removed(&mut self, _: &accesskit_consumer::Node) {}
        }
        let mut tree = accesskit_consumer::Tree::new(update(&with("option", "Dune")), true);
        let mut moved = Changes(vec![]);
        tree.update_and_process_changes(update(&with("option", "Elder")), &mut moved);
        assert_eq!(moved.0, [], "a new label keeps the node");
        tree.update_and_process_changes(update(&with("button", "Elder")), &mut moved);
        assert_eq!(moved.0, [(Some(Role::ListBoxOption), Some(Role::Button))]);
        // Its lines are new along with it.
        tree.update_and_process_changes(update(&with("textbox", "Elder")), &mut moved);
        tree.update_and_process_changes(update(&with("searchbox", "Elder")), &mut moved);
        assert_eq!(moved.0.last(), Some(&(Some(Role::TextInput), Some(Role::SearchInput))));
        assert_ne!(with("textbox", "").line_id(2, 0), with("searchbox", "").line_id(2, 0));
    }

    #[test]
    fn accesskit_accepts_the_grafted_tree() {
        let p = program(NODES, BOTH);
        let window = NodeId(0);
        let mut top = accesskit::Node::new(Role::Window);
        top.set_children([p.node_id(1)]);
        let mut nodes = p.build(None);
        nodes.push((window, top));
        let update = accesskit::TreeUpdate {
            nodes,
            tree: Some(accesskit::Tree::new(window)),
            tree_id: accesskit::TreeId::ROOT,
            focus: p.node_id(p.tree.focus),
        };
        let tree = accesskit_consumer::Tree::new(update, true);
        let focus = tree.state().focus().unwrap();
        assert_eq!((focus.role(), focus.value().as_deref()), (Role::MultilineTextInput, Some("añb\ncd")));
        assert!(focus.supports_text_ranges());
    }

    /// AccessKit never finds the start of a line after an empty field when
    /// both are the text of the same node.
    #[test]
    fn nothing_has_the_text_of_two_fields() {
        let p = program(
            r#"[{"id":1,"role":"group","children":[2,3,4,5]},{"id":2,"role":"textbox","value":"GET"},{"id":3,"role":"textbox","value":""},
                {"id":4,"role":"combobox","value":"JSON"},{"id":5,"role":"document","value":"Form","children":[6]},
                {"id":6,"role":"group","children":[7,8]},{"id":7,"role":"textbox","value":""},{"id":8,"role":"textbox","value":"b"}]"#,
            BOTH,
        );
        assert!(p.is_container());
        let window = NodeId(0);
        let mut top = accesskit::Node::new(Role::Group);
        top.set_children([p.node_id(1)]);
        let mut nodes = p.build(None);
        nodes.push((window, top));
        let update = accesskit::TreeUpdate {
            nodes,
            tree: Some(accesskit::Tree::new(window)),
            tree_id: accesskit::TreeId::ROOT,
            focus: p.node_id(2),
        };
        let tree = accesskit_consumer::Tree::new(update, true);
        let text = |id| {
            let id = p.node_id(id);
            let node = tree.state().root().children().next().unwrap();
            let mut todo = vec![node];
            while let Some(n) = todo.pop() {
                if n.locate().0 == id {
                    return n.supports_text_ranges().then(|| n.document_range().text());
                }
                todo.extend(n.children());
            }
            panic!("not in the tree");
        };
        assert_eq!([1, 2, 3, 4, 5].map(text), [None, Some("GET".into()), Some("".into()), Some("JSON".into()), Some("Form".into())]);
        assert_eq!([7, 8].map(text), [None, None]);
        assert_eq!(built(&p, 8).value(), Some("b"));
    }

    #[test]
    fn only_changes_since_a_program_appeared_are_announced() {
        let live = |settled: &mut Settled, text: &str| {
            let mut p = program(
                &format!(r#"[{{"id":1,"role":"group","children":[2,3]}},{{"id":2,"role":"button"}},{{"id":3,"role":"status","label":"{text}"}}]"#),
                BOTH,
            );
            settled.update(Some(&mut p), Instant::now());
            built(&p, 3).live()
        };
        let mut settled = Settled::default();
        assert_eq!(live(&mut settled, "5 results"), None);
        assert_eq!(live(&mut settled, "5 results"), None);
        assert_eq!(live(&mut settled, "4 results"), Some(accesskit::Live::Polite));
        assert_eq!(live(&mut settled, "5 results"), Some(accesskit::Live::Polite), "going back is news too");
        settled.update(None, Instant::now());
        assert_eq!(live(&mut settled, "5 results"), None);
    }

    #[test]
    fn counts_wait_for_a_ticked_item() {
        let mut settled = Settled::default();
        let start = Instant::now();
        let mut show = |ms: u64, basil: bool, count: &str| {
            let mut p = program(
                &format!(
                    r#"[{{"id":1,"role":"listbox","children":[2,3]}},{{"id":2,"role":"option","label":"Basil","checked":{basil}}},
                        {{"id":3,"role":"status","label":"{count}"}}]"#
                ),
                BOTH,
            );
            let wait = settled.update(Some(&mut p), start + Duration::from_millis(ms));
            let node = built(&p, 3);
            (wait.is_some(), node.value().unwrap().to_string(), node.live().is_some())
        };
        let is = |wait, text: &str, live| (wait, text.to_string(), live);
        assert_eq!(show(0, false, "0 packed"), is(false, "0 packed", false));
        // The old text stays silent for as long as it's there.
        assert_eq!(show(10, true, "1 packed"), is(true, "0 packed", false));
        assert_eq!(show(100, true, "1 packed"), is(false, "0 packed", false));
        assert_eq!(show(160, true, "1 packed"), is(false, "1 packed", true));
        // By itself a count doesn't wait.
        assert_eq!(show(170, true, "one packed"), is(false, "one packed", true));
        // Unticking and ticking again quickly only says the last one.
        assert_eq!(show(200, false, "0 packed"), is(true, "one packed", true));
        assert_eq!(show(300, true, "1 packed"), is(true, "one packed", true));
        assert_eq!(show(400, true, "1 packed"), is(false, "one packed", true));
        assert_eq!(show(450, true, "1 packed"), is(false, "1 packed", true));
    }

    #[test]
    fn every_role_in_the_spec_is_mapped() {
        for name in "group region heading paragraph text separator toolbar document log status alert timer figure image note code terminal \
            button link checkbox radio radiogroup switch textbox searchbox combobox slider spinbutton progressbar meter scrollbar \
            list listitem listbox option menu menubar menuitem menuitemcheckbox menuitemradio tablist tab tabpanel tree treeitem \
            table grid row rowgroup cell gridcell columnheader rowheader dialog alertdialog tooltip"
            .split_whitespace()
        {
            let node = Node::parse(&serde_json::json!({"id": 1, "role": name})).unwrap();
            assert_ne!(role(&node), Role::GenericContainer, "{name}");
        }
    }
}
