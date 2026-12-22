//! The tree model (§7) and how updates change it (§8).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Deserializer};

use crate::MAX_NODES;

const MAX_DEPTH: usize = 64;
const MAX_CHILDREN: usize = 2000;
const MAX_TEXT: usize = 1024;
const MAX_VALUE: usize = 16 * 1024;
const MAX_CUSTOM_ACTIONS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    False,
    True,
    Mixed,
}

impl<'de> Deserialize<'de> for Checked {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Bool(bool),
            Text(String),
        }
        match Wire::deserialize(d)? {
            Wire::Bool(true) => Ok(Self::True),
            Wire::Bool(false) => Ok(Self::False),
            Wire::Text(s) if s == "mixed" => Ok(Self::Mixed),
            Wire::Text(_) => Err(serde::de::Error::custom("checked must be true, false or \"mixed\"")),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Live {
    Off,
    Polite,
    Assertive,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CustomAction {
    pub id: u16,
    pub label: String,
}

/// A caret or selection, in code points into the node's value.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub focus: usize,
}

/// A node as sent (§7.3). Unknown fields are ignored.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Node {
    pub id: u32,
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    pub description: Option<String>,
    pub placeholder: Option<String>,
    #[serde(default)]
    pub children: Vec<u32>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub custom_actions: Vec<CustomAction>,
    pub selected: Option<bool>,
    pub checked: Option<Checked>,
    pub expanded: Option<bool>,
    pub pressed: Option<bool>,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub invalid: bool,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub multiline: bool,
    #[serde(default)]
    pub multiselectable: bool,
    #[serde(default)]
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
    #[serde(default)]
    pub labelled_by: Vec<u32>,
    #[serde(default)]
    pub described_by: Vec<u32>,
    #[serde(default)]
    pub controls: Vec<u32>,
    pub active: Option<u32>,
    pub sel: Option<Selection>,
    /// `[col, row, cols, rows]` in cells, relative to the region.
    pub bounds: Option<[i32; 4]>,
    pub lang: Option<String>,
}

impl Node {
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

    /// Checks the limits (§13) and makes the text safe to show (§12.1).
    fn sanitise(&mut self) -> Result<(), Reject> {
        let id = self.id;
        let bad = |why| Err(Reject::Node(id, why));
        if id == 0 {
            return bad("id 0 is reserved");
        }
        if self.children.len() > MAX_CHILDREN {
            return bad("too many children");
        }
        if self.custom_actions.len() > MAX_CUSTOM_ACTIONS || self.custom_actions.iter().any(|a| a.id == 0) {
            return bad("bad custom_actions");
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

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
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
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct Region {
    pub rows: usize,
    #[serde(default)]
    pub cursor: Option<usize>,
}

impl Region {
    /// How many rows above the cursor's the region starts.
    pub fn above(self) -> usize {
        self.cursor.unwrap_or(self.rows.saturating_sub(1))
    }
}

/// An update as sent (§8.1).
#[derive(Clone, Debug, Deserialize)]
pub struct Update {
    pub seq: u64,
    #[serde(default)]
    pub full: bool,
    root: Option<u32>,
    focus: Option<u32>,
    name: Option<String>,
    presentation: Option<Presentation>,
    /// `None` when absent, `Some(None)` when null.
    #[serde(default, deserialize_with = "present")]
    region: Option<Option<Region>>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    removed: Vec<u32>,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Region>>, D::Error> {
    Option::deserialize(d).map(Some)
}

/// Why an update was discarded. Never includes the update's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reject {
    Malformed(String),
    /// An incremental update that doesn't follow the last one applied.
    OutOfSequence { expected: Option<u64>, got: u64 },
    Missing(&'static str),
    Node(u32, &'static str),
    TooManyNodes(usize),
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(why) => write!(f, "malformed: {why}"),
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
            tree.name = clean_text(name).ok_or(Reject::Malformed("bad name".into()))?;
        }
        tree.root = update.root.unwrap_or(tree.root);
        tree.focus = update.focus.unwrap_or(tree.focus);
        tree.presentation = update.presentation.unwrap_or(tree.presentation);
        tree.region = update.region.unwrap_or(tree.region);

        if update.nodes.len() > MAX_NODES {
            return Err(Reject::TooManyNodes(update.nodes.len()));
        }
        let mut sent = HashSet::new();
        for mut node in update.nodes {
            node.sanitise()?;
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
        serde_json::from_str(json).unwrap()
    }

    fn full() -> Tree {
        let json = r#"{"full":true,"seq":1,"root":1,"focus":3,"name":"t","nodes":[
            {"id":1,"role":"group","children":[2,3]},{"id":2,"role":"text","children":[4]},
            {"id":3,"role":"option"},{"id":4,"role":"text"}]}"#;
        Tree::apply(None, update(json)).unwrap()
    }

    fn apply(json: &str) -> Result<Tree, Reject> {
        Tree::apply(Some(&full()), update(json))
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
            Tree::apply(None, serde_json::from_value(json).unwrap())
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
