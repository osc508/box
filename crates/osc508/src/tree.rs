//! The tree model (§7) and how updates change it (§8).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::MAX_NODES;
use crate::session::{NUMERIC_ACTIONS, TEXT_ACTIONS};

const MAX_DEPTH: usize = 64;
const MAX_CHILDREN: usize = 2000;
const MAX_TEXT: usize = 1024;
const MAX_VALUE: usize = 16 * 1024;
const MAX_CUSTOM_ACTIONS: usize = 16;
/// How many ids count of each list of related nodes.
const MAX_RELATED: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    False,
    True,
    Mixed,
}

impl Checked {
    fn parse(from: &Value) -> Option<Self> {
        match from {
            Value::Bool(true) => Some(Self::True),
            Value::Bool(false) => Some(Self::False),
            Value::String(s) if s == "mixed" => Some(Self::Mixed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    Off,
    Polite,
    Assertive,
}

impl Live {
    pub(crate) fn parse(from: &Value) -> Option<Self> {
        match from.as_str()? {
            "off" => Some(Self::Off),
            "polite" => Some(Self::Polite),
            "assertive" => Some(Self::Assertive),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CustomAction {
    pub id: u16,
    pub label: String,
}

impl CustomAction {
    fn parse(from: &Value) -> Option<Self> {
        let id = from.get("id").and_then(count)?.try_into().ok().filter(|id| *id > 0)?;
        Some(Self { id, label: from.get("label")?.as_str()?.to_owned() })
    }
}

fn is_action(name: &str) -> bool {
    TEXT_ACTIONS.contains(&name) || NUMERIC_ACTIONS.iter().any(|(n, _)| *n == name)
}

/// A caret or selection, in code points into the node's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub focus: usize,
}

impl Selection {
    fn parse(from: &Value) -> Option<Self> {
        let offset = |key| from.get(key).and_then(count).map(|n| n as usize);
        Some(Self { anchor: offset("anchor")?, focus: offset("focus")? })
    }
}

fn bounds(from: &Value) -> Option<[i32; 4]> {
    let cell = |v: &Value| i32::try_from(integer(v)?).ok().filter(|n| n.abs() <= 65535);
    let cells: Option<Vec<i32>> = from.as_array()?.iter().map(cell).collect();
    cells?.try_into().ok().filter(|[_, _, cols, rows]: &[i32; 4]| *cols >= 0 && *rows >= 0)
}

/// A node (§7.3), without the fields that couldn't be used (§8.6). `active`,
/// `sel` and `protected` are now `active_descendant`, `selection` and `secret`
/// in the protocol.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: u32,
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    pub description: Option<String>,
    pub placeholder: Option<String>,
    pub children: Vec<u32>,
    pub actions: Vec<String>,
    pub custom_actions: Vec<CustomAction>,
    pub selected: Option<bool>,
    pub checked: Option<Checked>,
    pub expanded: Option<bool>,
    pub pressed: Option<bool>,
    pub busy: bool,
    pub disabled: bool,
    pub hidden: bool,
    pub required: bool,
    pub invalid: bool,
    pub protected: bool,
    pub multiline: bool,
    pub multiselectable: bool,
    pub readonly: bool,
    pub num: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    pub pos: Option<usize>,
    pub size: Option<usize>,
    pub level: Option<usize>,
    pub rows: Option<usize>,
    pub cols: Option<usize>,
    pub row: Option<usize>,
    pub col: Option<usize>,
    pub live: Option<Live>,
    pub labelled_by: Vec<u32>,
    pub described_by: Vec<u32>,
    pub controls: Vec<u32>,
    pub active: Option<u32>,
    pub sel: Option<Selection>,
    /// `[col, row, cols, rows]` in cells, relative to the region.
    pub bounds: Option<[i32; 4]>,
    pub lang: Option<String>,
}

/// A number without a fraction, however it's written: `2.0` is 2.
fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|n| n.fract() == 0.0 && n.abs() < 2f64.powi(53)).map(|n| n as i64))
}

fn count(v: &Value) -> Option<u32> {
    integer(v)?.try_into().ok()
}

fn node_id(v: &Value) -> Option<u32> {
    count(v).filter(|id| *id > 0)
}

/// A list the tree depends on, so it can't be ignored if it's wrong.
fn list<'a>(from: &'a Map<String, Value>, key: &'static str) -> Result<&'a [Value], Reject> {
    match from.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(Reject::Invalid(key)),
    }
}

impl Node {
    /// Reads a node, leaving out what can't be used. Only a mistake in
    /// what the tree's shape depends on, a broken limit (§13) or a control
    /// character (§12.1) is an error (§8.6).
    pub fn parse(from: &Value) -> Result<Self, Reject> {
        let from = from.as_object().ok_or(Reject::Invalid("node"))?;
        let id = from.get("id").and_then(node_id).ok_or(Reject::Invalid("id"))?;
        let children = list(from, "children")?;
        if children.len() > MAX_CHILDREN {
            return Err(Reject::Node(id, "too many children"));
        }
        let text = |key: &str| from.get(key)?.as_str().map(str::to_owned);
        let state = |key: &str| from.get(key)?.as_bool();
        let flag = |key: &str| state(key).unwrap_or(false);
        let number = |key: &str| from.get(key)?.as_f64().filter(|n| n.is_finite());
        let index = |key: &str| from.get(key).and_then(count).map(|n| n as usize);
        let ordinal = |key: &str| index(key).filter(|n| *n > 0);
        let items = |key: &str| from.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        // Only the first different ids count, up to a limit.
        let ids = |key: &str| {
            let mut kept = Vec::new();
            for id in items(key).iter().filter_map(node_id) {
                if !kept.contains(&id) {
                    kept.push(id);
                    if kept.len() == MAX_RELATED {
                        break;
                    }
                }
            }
            kept
        };

        // Draft 0.3.22 gave these fields new names, but programs that are
        // already out still send the old ones. The new name wins.
        let renamed = |new: &str, old: &str| from.get(new).filter(|v| !v.is_null()).or_else(|| from.get(old));
        // Any mistake counts as true, so it can't expose a password.
        let hides = |key: &str| !matches!(from.get(key), None | Some(Value::Null | Value::Bool(false)));

        let actions: Vec<&str> = items("actions").iter().filter_map(Value::as_str).collect();
        if actions.iter().any(|a| a.contains(char::is_control)) {
            return Err(Reject::Node(id, "control character in actions"));
        }
        if items("custom_actions").len() > MAX_CUSTOM_ACTIONS {
            return Err(Reject::Node(id, "too many custom_actions"));
        }
        let mut node = Node {
            id,
            role: text("role").unwrap_or_else(|| "generic".into()),
            label: text("label"),
            value: text("value"),
            description: text("description"),
            placeholder: text("placeholder"),
            children: children.iter().map(node_id).collect::<Option<_>>().ok_or(Reject::Node(id, "bad child"))?,
            actions: actions.into_iter().filter(|a| is_action(a)).map(str::to_owned).collect(),
            custom_actions: items("custom_actions").iter().filter_map(CustomAction::parse).collect(),
            selected: state("selected"),
            checked: from.get("checked").and_then(Checked::parse),
            expanded: state("expanded"),
            pressed: state("pressed"),
            busy: flag("busy"),
            disabled: flag("disabled"),
            hidden: flag("hidden"),
            required: flag("required"),
            invalid: flag("invalid"),
            protected: hides("secret") || hides("protected"),
            multiline: flag("multiline"),
            multiselectable: flag("multiselectable"),
            readonly: flag("readonly"),
            num: number("num"),
            min: number("min"),
            max: number("max"),
            step: number("step"),
            pos: ordinal("pos"),
            size: index("size"),
            level: ordinal("level"),
            rows: index("rows"),
            cols: index("cols"),
            row: index("row"),
            col: index("col"),
            live: from.get("live").and_then(Live::parse),
            labelled_by: ids("labelled_by"),
            described_by: ids("described_by"),
            controls: ids("controls"),
            active: renamed("active_descendant", "active").and_then(node_id),
            sel: renamed("selection", "sel").and_then(Selection::parse),
            bounds: from.get("bounds").and_then(bounds),
            lang: text("lang"),
        };
        node.sanitise()?;
        Ok(node)
    }

    /// Live region politeness, including what the role implies (§7.4).
    pub fn liveness(&self) -> Live {
        self.live.unwrap_or(match self.role.as_str() {
            "status" => Live::Polite,
            "alert" => Live::Assertive,
            _ => Live::Off,
        })
    }

    pub fn accepts(&self, action: &str) -> bool {
        self.actions.iter().any(|a| a == action)
    }

    /// Checks the text against the limits (§13) and makes it safe to show
    /// (§12.1).
    fn sanitise(&mut self) -> Result<(), Reject> {
        let id = self.id;
        let bad = |why| Err(Reject::Node(id, why));
        if self.role.contains(char::is_control) {
            return bad("control character in role");
        }
        let short = [&mut self.label, &mut self.description, &mut self.placeholder, &mut self.lang];
        let labels = self.custom_actions.iter_mut().map(|a| &mut a.label);
        for text in short.into_iter().flatten().chain(labels) {
            if text.len() > MAX_TEXT {
                return bad("text too long");
            }
            if !clean(text, false) {
                return bad("control character in text");
            }
        }
        if self.protected {
            // Must be absent (§12.3), so it's dropped if it isn't.
            self.value = None;
            self.sel = None;
        }
        if let Some(value) = &mut self.value {
            if value.len() > MAX_VALUE {
                return bad("value too long");
            }
            let multiline = self.multiline || matches!(self.role.as_str(), "document" | "code" | "log");
            if !clean(value, multiline) {
                return bad("control character in value");
            }
        }
        Ok(())
    }
}

/// Replaces bidirectional overrides and isolates with zero-width spaces,
/// one for one so `sel` offsets still line up. False if `text` has a
/// control character it shouldn't: only newline and tab, and only in
/// multi-line values.
fn clean(text: &mut String, multiline: bool) -> bool {
    if text.chars().any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\t'))) {
        return false;
    }
    let is_bidi = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    if text.contains(is_bidi) {
        *text = text.replace(is_bidi, "\u{200b}");
    }
    true
}

/// Cleans a short string that isn't part of a node, or `None` if it
/// breaks a limit.
pub(crate) fn clean_text(mut text: String) -> Option<String> {
    (text.len() <= MAX_TEXT && clean(&mut text, false)).then_some(text)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presentation {
    /// The tree stands in for the surface's cells.
    #[default]
    Replace,
    /// The tree adds to the surface's cells.
    Supplement,
}

/// An inline program's part of the screen: `rows` rows, with the cursor on
/// row `cursor` of them once a frame is drawn, the last one if it's left
/// out (§7.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub rows: usize,
    pub cursor: Option<usize>,
}

impl Region {
    fn parse(from: &Value) -> Option<Self> {
        let rows = from.get("rows").and_then(count).filter(|n| (1..=65535).contains(n))?;
        let cursor = from.get("cursor").and_then(count).filter(|n| *n < rows);
        Some(Self { rows: rows as usize, cursor: cursor.map(|n| n as usize) })
    }

    /// How many rows above the cursor's the region starts.
    pub fn above(self) -> usize {
        self.cursor.unwrap_or(self.rows.saturating_sub(1))
    }
}

/// An update (§8.1), without the fields that couldn't be used (§8.6).
#[derive(Clone, Debug)]
pub struct Update {
    pub seq: u64,
    pub full: bool,
    root: Option<u32>,
    focus: Option<u32>,
    name: Option<String>,
    presentation: Option<Presentation>,
    /// `None` when absent, `Some(None)` when null.
    region: Option<Option<Region>>,
    nodes: Vec<Node>,
    /// Ids that no node can have are left out.
    removed: Vec<u32>,
}

impl Update {
    /// Reads a payload. `Reject::Incomplete` means it didn't decode, which
    /// is no reason to drop the tree there is (§3.3).
    pub fn parse(json: &[u8]) -> Result<Self, Reject> {
        // serde's messages can quote the input, so only say where.
        let from: Map<String, Value> =
            serde_json::from_slice(json).map_err(|e| Reject::Incomplete { line: e.line(), column: e.column() })?;
        let nodes = list(&from, "nodes")?;
        if nodes.len() > MAX_NODES {
            return Err(Reject::TooManyNodes(nodes.len()));
        }
        let removed: Option<Vec<i64>> = list(&from, "removed")?.iter().map(integer).collect();
        Ok(Self {
            seq: from.get("seq").and_then(integer).and_then(|n| n.try_into().ok()).filter(|n| *n < 1 << 53).ok_or(Reject::Invalid("seq"))?,
            full: from.get("full").and_then(Value::as_bool).unwrap_or(false),
            root: match from.get("root") {
                None | Some(Value::Null) => None,
                Some(root) => Some(node_id(root).ok_or(Reject::Invalid("root"))?),
            },
            // One that can't be an id names no node, like 0.
            focus: from.get("focus").and_then(integer).map(|n| n.try_into().unwrap_or(0)),
            name: from.get("name").and_then(Value::as_str).map(str::to_owned),
            presentation: match from.get("presentation").and_then(Value::as_str) {
                Some("replace") => Some(Presentation::Replace),
                Some("supplement") => Some(Presentation::Supplement),
                _ => None,
            },
            region: match from.get("region") {
                Some(Value::Null) => Some(None),
                region => region.and_then(Region::parse).map(Some),
            },
            nodes: nodes.iter().map(Node::parse).collect::<Result<_, _>>()?,
            removed: removed.ok_or(Reject::Invalid("removed"))?.into_iter().filter_map(|n| n.try_into().ok()).collect(),
        })
    }
}

/// Why an update was discarded. Never includes the update's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reject {
    /// The payload isn't a JSON object.
    Incomplete { line: usize, column: usize },
    /// A field the tree depends on is missing or wrong.
    Invalid(&'static str),
    BadName,
    /// An incremental update that doesn't follow the last one applied.
    OutOfSequence { expected: Option<u64>, got: u64 },
    Missing(&'static str),
    Node(u32, &'static str),
    TooManyNodes(usize),
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Incomplete { line, column } => write!(f, "bad JSON at line {line} column {column}"),
            Self::Invalid(field) => write!(f, "invalid {field}"),
            Self::BadName => write!(f, "name too long, or has a control character"),
            Self::OutOfSequence { expected: Some(e), got } => write!(f, "seq {got}, expected {e}"),
            Self::OutOfSequence { expected: None, got } => write!(f, "incremental seq {got} with no tree"),
            Self::Missing(field) => write!(f, "full update without {field}"),
            Self::Node(id, why) => write!(f, "node {id}: {why}"),
            Self::TooManyNodes(n) => write!(f, "{n} nodes"),
        }
    }
}

/// A program's whole tree. Every node is reachable from `root`, has one
/// parent, and lists only children that exist.
#[derive(Clone, Debug, PartialEq)]
pub struct Tree {
    pub name: String,
    pub seq: u64,
    pub root: u32,
    /// The focused node, or the root if the program named one it hasn't got.
    pub focus: u32,
    pub presentation: Presentation,
    pub region: Option<Region>,
    pub nodes: HashMap<u32, Arc<Node>>,
}

impl Tree {
    /// The tree after `update`, given the tree before it. The old tree is
    /// left alone, so a rejected update changes nothing.
    pub fn apply(old: Option<&Tree>, update: Update) -> Result<Tree, Reject> {
        let mut tree = if update.full {
            Tree {
                name: update.name.clone().ok_or(Reject::Missing("name"))?,
                seq: update.seq,
                root: update.root.ok_or(Reject::Missing("root"))?,
                focus: update.focus.ok_or(Reject::Missing("focus"))?,
                presentation: Presentation::default(),
                region: None,
                nodes: HashMap::new(),
            }
        } else {
            let expected = old.map(|t| t.seq.wrapping_add(1));
            match old {
                Some(t) if expected == Some(update.seq) => t.clone(),
                _ => return Err(Reject::OutOfSequence { expected, got: update.seq }),
            }
        };
        tree.seq = update.seq;
        if let Some(name) = update.name {
            tree.name = clean_text(name).ok_or(Reject::BadName)?;
        }
        tree.root = update.root.unwrap_or(tree.root);
        tree.focus = update.focus.unwrap_or(tree.focus);
        tree.presentation = update.presentation.unwrap_or(tree.presentation);
        tree.region = update.region.unwrap_or(tree.region);

        let mut sent = HashSet::new();
        for node in update.nodes {
            if !sent.insert(node.id) {
                return Err(Reject::Node(node.id, "sent twice in one update"));
            }
            tree.nodes.insert(node.id, Arc::new(node));
        }
        for id in update.removed {
            tree.nodes.remove(&id);
        }
        let reachable = tree.walk()?;
        tree.nodes.retain(|id, _| reachable.contains(id));
        if tree.nodes.len() > MAX_NODES {
            return Err(Reject::TooManyNodes(tree.nodes.len()));
        }
        if !tree.nodes.contains_key(&tree.focus) {
            tree.focus = tree.root;
        }
        Ok(tree)
    }

    /// The nodes that are exposed: not hidden, nor inside one that is.
    pub fn shown(&self) -> HashSet<u32> {
        let mut shown = HashSet::new();
        let mut todo = vec![self.root];
        while let Some(id) = todo.pop() {
            if let Some(node) = self.nodes.get(&id).filter(|n| !n.hidden) {
                shown.insert(id);
                todo.extend(&node.children);
            }
        }
        shown
    }

    /// The focused node, or if it isn't in `shown`, the nearest one around it
    /// that is. The root if there's none.
    pub fn shown_focus(&self, shown: &HashSet<u32>) -> u32 {
        let mut focus = self.focus;
        while !shown.contains(&focus) && focus != self.root {
            focus = self.nodes.values().find(|n| n.children.contains(&focus)).map_or(self.root, |n| n.id);
        }
        focus
    }

    /// Every node under the root, checking the tree's shape on the way.
    /// Accessibility APIs can't take a node with two parents, or a cycle.
    fn walk(&self) -> Result<HashSet<u32>, Reject> {
        let mut seen = HashSet::from([self.root]);
        let mut todo = vec![(self.root, 1)];
        while let Some((id, depth)) = todo.pop() {
            let node = self.nodes.get(&id).ok_or(Reject::Node(id, "listed but doesn't exist"))?;
            if depth > MAX_DEPTH {
                return Err(Reject::Node(id, "too deep"));
            }
            for &child in &node.children {
                if !seen.insert(child) {
                    return Err(Reject::Node(child, "has more than one parent"));
                }
                todo.push((child, depth + 1));
            }
        }
        Ok(seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(json: &str) -> Update {
        Update::parse(json.as_bytes()).unwrap()
    }

    fn full() -> Tree {
        let json = r#"{"full":true,"seq":1,"root":1,"focus":3,"name":"t","nodes":[
            {"id":1,"role":"group","children":[2,3]},{"id":2,"role":"text","children":[4]},
            {"id":3,"role":"option"},{"id":4,"role":"text"}]}"#;
        Tree::apply(None, update(json)).unwrap()
    }

    fn apply(json: &str) -> Result<Tree, Reject> {
        Tree::apply(Some(&full()), Update::parse(json.as_bytes())?)
    }

    #[test]
    fn incremental_updates_replace_whole_nodes_and_keep_the_rest() {
        let t = apply(r#"{"seq":2,"focus":2,"nodes":[{"id":3,"role":"option","selected":true}]}"#).unwrap();
        assert_eq!((t.seq, t.focus, t.nodes.len()), (2, 2, 4));
        assert_eq!(t.nodes[&3].selected, Some(true));
        let t = Tree::apply(Some(&t), update(r#"{"seq":3,"nodes":[{"id":3,"role":"option"}]}"#)).unwrap();
        assert_eq!(t.nodes[&3].selected, None);
    }

    #[test]
    fn unreachable_nodes_go_with_their_parent() {
        let t = apply(r#"{"seq":2,"nodes":[{"id":1,"role":"group","children":[3]}]}"#).unwrap();
        let mut ids: Vec<_> = t.nodes.into_keys().collect();
        ids.sort();
        assert_eq!(ids, [1, 3]);
    }

    #[test]
    fn a_removed_focus_falls_back_to_the_root() {
        let t = apply(r#"{"seq":2,"nodes":[{"id":1,"role":"group","children":[2]}],"removed":[3]}"#).unwrap();
        assert_eq!(t.focus, 1);
    }

    #[test]
    fn broken_shapes_are_rejected() {
        for (json, why) in [
            (r#"{"seq":2,"nodes":[{"id":3,"role":"option","children":[9]}]}"#, Reject::Node(9, "listed but doesn't exist")),
            (r#"{"seq":2,"removed":[4]}"#, Reject::Node(4, "listed but doesn't exist")),
            (r#"{"seq":2,"nodes":[{"id":3,"role":"option","children":[4]}]}"#, Reject::Node(4, "has more than one parent")),
            (r#"{"seq":2,"nodes":[{"id":4,"role":"text","children":[1]}]}"#, Reject::Node(1, "has more than one parent")),
            (r#"{"seq":3}"#, Reject::OutOfSequence { expected: Some(2), got: 3 }),
            (r#"{"seq":9,"full":true,"root":1,"focus":1}"#, Reject::Missing("name")),
        ] {
            assert_eq!(apply(json).unwrap_err(), why, "{json}");
        }
    }

    #[test]
    fn depth_is_limited() {
        let chain = |n: u32| {
            let nodes: Vec<_> = (1..=n)
                .map(|i| if i < n { serde_json::json!({"id":i,"role":"group","children":[i+1]}) } else { serde_json::json!({"id":i,"role":"group"}) })
                .collect();
            let json = serde_json::json!({"full":true,"seq":1,"root":1,"focus":1,"name":"t","nodes":nodes});
            Tree::apply(None, update(&json.to_string()))
        };
        assert!(chain(64).is_ok());
        assert_eq!(chain(65).unwrap_err(), Reject::Node(65, "too deep"));
    }

    #[test]
    fn text_is_checked() {
        let node = |rest: &str| apply(&format!(r#"{{"seq":2,"nodes":[{{"id":3,"role":"textbox",{rest}}}]}}"#)).map(|t| t.nodes[&3].clone());
        assert!(node(r#""label":"a\u001b[31m""#).is_err());
        assert!(node(r#""value":"a\nb""#).is_err());
        assert!(node(r#""value":"a\nb\tc","multiline":true"#).is_ok());
        assert!(node(r#""label":"a\tb","multiline":true"#).is_err());
        for (role, ok) in [("document", true), ("code", true), ("log", true), ("text", false)] {
            let json = format!(r#"{{"seq":2,"nodes":[{{"id":3,"role":"{role}","value":"fn\n\tx"}}]}}"#);
            assert_eq!(apply(&json).is_ok(), ok, "{role}");
        }
        assert!(node(&format!(r#""label":"{}""#, "x".repeat(1025))).is_err());
        assert_eq!(node(r#""label":"a\u202eb""#).unwrap().label.as_deref(), Some("a\u{200b}b"));
        assert_eq!(node(r#""value":"hunter2","protected":true"#).unwrap().value, None);
    }

    #[test]
    fn takes_new_and_old_names() {
        let node = |rest: &str| {
            let json = format!(r#"{{"seq":2,"nodes":[{{"id":3,"role":"combobox","value":"hunter2",{rest}}}]}}"#);
            apply(&json).unwrap().nodes[&3].clone()
        };
        for fields in [
            r#""active_descendant":7,"selection":{"anchor":1,"focus":2}"#,
            r#""active":7,"sel":{"anchor":1,"focus":2}"#,
            // The new name wins, whichever comes first, unless it's null.
            r#""active_descendant":7,"active":8,"sel":{"anchor":0,"focus":0},"selection":{"anchor":1,"focus":2}"#,
            r#""active_descendant":null,"active":7,"selection":null,"sel":{"anchor":1,"focus":2}"#,
        ] {
            let node = node(fields);
            assert_eq!(node.active, Some(7), "{fields}");
            assert_eq!(node.sel, Some(Selection { anchor: 1, focus: 2 }), "{fields}");
        }
        // Either one hides a password, whatever the other says.
        for fields in [
            r#""secret":true"#,
            r#""secret":"no""#,
            r#""secret":0"#,
            r#""secret":true,"protected":false"#,
            r#""secret":false,"protected":true"#,
        ] {
            let node = node(&format!(r#"{fields},"selection":{{"anchor":7,"focus":7}}"#));
            assert!(node.protected, "{fields}");
            assert_eq!((&node.value, node.sel), (&None, None), "{fields}");
        }
        assert!(!node(r#""secret":false,"protected":null"#).protected);
    }

    #[test]
    fn region_is_unchanged_when_absent_and_cleared_when_null() {
        let t = apply(r#"{"seq":2,"region":{"rows":5}}"#).unwrap();
        let t = Tree::apply(Some(&t), update(r#"{"seq":3}"#)).unwrap();
        assert_eq!(t.region, Some(Region { rows: 5, cursor: None }));
        assert_eq!(t.region.unwrap().above(), 4);
        let t = Tree::apply(Some(&t), update(r#"{"seq":4,"region":{"rows":5,"cursor":0}}"#)).unwrap();
        assert_eq!(t.region.unwrap().above(), 0);
        let t = Tree::apply(Some(&t), update(r#"{"seq":5,"region":null}"#)).unwrap();
        assert_eq!(t.region, None);
    }
}
