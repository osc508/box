//! The shared examples of OSC 508 messages, copied from `tests/` in
//! <https://github.com/osc508/spec>, which describes the format.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use osc508::inband::Reader;
use osc508::session::{Key, Session};
use osc508::tree::{Checked, Live, Node, Presentation, Reject, Tree, Update};
use serde_json::{Map, Value, json};

fn load(json: &str) -> Vec<Value> {
    serde_json::from_str(json).unwrap()
}

fn apply(old: Option<&Tree>, json: &Value) -> Result<Tree, Reject> {
    Tree::apply(old, Update::parse(json.as_str().unwrap().as_bytes())?)
}

fn node(n: &Node) -> Value {
    json!({
        "role": n.role, "label": n.label, "value": n.value, "children": n.children, "actions": n.actions,
        "custom_actions": n.custom_actions.iter().map(|a| json!({"id": a.id, "label": a.label})).collect::<Vec<_>>(),
        "selected": n.selected, "busy": n.busy, "protected": n.protected, "num": n.num, "pos": n.pos, "size": n.size,
        "level": n.level, "row": n.row, "bounds": n.bounds, "labelled_by": n.labelled_by, "described_by": n.described_by, "controls": n.controls,
        "checked": n.checked.map(|c| match c {
            Checked::True => json!(true),
            Checked::False => json!(false),
            Checked::Mixed => json!("mixed"),
        }),
        "live": n.live.map(|l| match l {
            Live::Off => "off",
            Live::Polite => "polite",
            Live::Assertive => "assertive",
        }),
        "sel": n.sel.map(|s| json!({"anchor": s.anchor, "focus": s.focus})),
    })
}

fn tree(t: &Tree) -> Value {
    let nodes: Map<_, _> = t.nodes.iter().map(|(id, n)| (id.to_string(), node(n))).collect();
    json!({
        "seq": t.seq, "root": t.root, "focus": t.focus, "name": t.name, "nodes": nodes,
        "presentation": if t.presentation == Presentation::Replace { "replace" } else { "supplement" },
        "region": t.region.map(|r| json!({"rows": r.rows, "cursor": r.above()})),
    })
}

/// Whether `got` has what `want` lists. A field that's absent, false or
/// empty matches null.
fn check(want: &Value, got: &Value, at: &str) {
    match want {
        Value::Object(fields) if !at.ends_with("/sel") && !at.ends_with("/region") => {
            for (key, want) in fields {
                let known = got.get(key);
                assert!(known.is_some() || at.ends_with("/nodes"), "{at}/{key} isn't compared");
                check(want, known.unwrap_or(&Value::Null), &format!("{at}/{key}"));
            }
        }
        Value::Null => assert!(got.is_null() || *got == json!(false) || *got == json!([]), "{at}: {got}"),
        // 5 and 5.0 are the same number.
        Value::Number(n) => assert_eq!(n.as_f64(), got.as_f64(), "{at}"),
        _ => assert_eq!(want, got, "{at}"),
    }
}

#[test]
fn updates() {
    for case in load(include_str!("shared/updates.json")) {
        let name = case["name"].as_str().unwrap();
        let mut before = None;
        for json in case["before"].as_array().into_iter().flatten() {
            before = Some(apply(before.as_ref(), json).unwrap());
        }
        let result = apply(before.as_ref(), &case["update"]);
        let kind = match &result {
            Ok(_) => "applied",
            Err(Reject::Incomplete { .. }) => "incomplete",
            Err(_) => "rejected",
        };
        assert_eq!(case["result"], kind, "{name}: {result:?}");
        if let Ok(t) = result {
            check(&case["expect"], &tree(&t), name);
        }
    }
}

#[test]
fn messages() {
    for case in load(include_str!("shared/messages.json")) {
        let mut now = Instant::now();
        let session = Mutex::new(Session::default());
        let mut reader = Reader::default();
        session.lock().unwrap().fix_key(Key::new([12345, 54321, 33333]).unwrap());
        session.lock().unwrap().set_wanted(true, now);
        reader.read(b"\x1b[?2508h", &session, now, |_| {}, |_| {});
        for write in case["writes"].as_array().unwrap() {
            now += Duration::from_millis(write["after"].as_u64().unwrap());
            reader.read(write["bytes"].as_str().unwrap().as_bytes(), &session, now, |_| {}, |_| {});
        }
        let mut session = session.into_inner().unwrap();
        let announced: Vec<_> = session
            .take_announcements()
            .iter()
            .map(|a| json!({"text": a.text, "priority": if a.assertive { "assertive" } else { "polite" }}))
            .collect();
        let got = json!({"seq": session.tree().map(|t| t.seq), "announced": announced});
        assert_eq!(case["expect"], got, "{}", case["name"]);
    }
}
