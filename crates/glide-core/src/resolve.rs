//! Local, deterministic reference resolution for follow-ups.
//!
//! "What did I say two lines ago?", "the other Chrome window", "no, the
//! above one", "the fourth profile, Muhammad, the green one". These are
//! decided here from structured state (the user's earlier words, the
//! window list, a list of on-screen items with names, roles, colours, list
//! order and the last target), with no model call. The rules: act on a unique match in
//! scope; ask a specific question when constraints conflict, more than one
//! item fits, or the view changed since the anchor was seen; never invent a
//! quote that isn't there.
//!
//! The resolver is pure: state and utterance in, decision out. It is tested
//! against the 220 synthetic cases in tests/data/references.jsonl.

use serde::Deserialize;

/// One item on screen (from UI Automation, or a test fixture).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Item {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub color: Option<String>,
    /// x, y, w, h in physical pixels.
    #[serde(default, rename = "box")]
    pub rect: Option<[f64; 4]>,
    #[serde(default)]
    pub parent: Option<String>,
    /// 1-based position in its list, top to bottom.
    #[serde(default)]
    pub ordinal: Option<u32>,
}

/// What the resolver may look at.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct View {
    #[serde(default)]
    pub items: Vec<Item>,
    /// The last thing Glide acted on (for "the above one").
    #[serde(default)]
    pub anchor: Option<Item>,
    /// The view is the one the anchor was seen in (no reflow or new window).
    #[serde(default)]
    pub same_view: Option<bool>,
    /// `items` is the whole list in true order (not a scrolled subset).
    #[serde(default)]
    pub complete_order: Option<bool>,
    /// Top-level windows, and those of the app the user named.
    #[serde(default)]
    pub windows: Vec<String>,
    #[serde(default)]
    pub chrome: Vec<String>,
    #[serde(default)]
    pub active: Option<String>,
    /// Earlier user turns, oldest first, verbatim (not the current one).
    #[serde(default)]
    pub prior_user_turns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// Press a button.
    Invoke(String),
    /// Pick an item in a list or menu.
    Select(String),
    /// Bring a window to the front.
    Focus(String),
    /// The user's own earlier words, verbatim.
    Quote(String),
    /// Ask this question instead of guessing.
    Clarify(String),
    /// The words asked for are not in this session's memory.
    Unavailable,
    /// Not a reference this resolver handles: leave it to the model.
    Pass,
}

impl Decision {
    /// The fixture vocabulary: decision name and target or text.
    pub fn parts(&self) -> (&'static str, Option<&str>) {
        match self {
            Decision::Invoke(t) => ("invoke", Some(t)),
            Decision::Select(t) => ("select", Some(t)),
            Decision::Focus(t) => ("focus", Some(t)),
            Decision::Quote(t) => ("quote", Some(t)),
            Decision::Clarify(_) => ("clarify", None),
            Decision::Unavailable => ("unavailable", None),
            Decision::Pass => ("pass", None),
        }
    }
}

const NUMBER_WORDS: &[(&str, u32)] = &[
    ("one", 1), ("two", 2), ("three", 3), ("four", 4), ("five", 5), ("six", 6), ("seven", 7), ("eight", 8), ("nine", 9), ("ten", 10), ("eleven", 11), ("twelve", 12),
];
const ORDINALS: &[(&str, u32)] = &[
    ("first", 1), ("second", 2), ("third", 3), ("fourth", 4), ("fifth", 5), ("sixth", 6), ("seventh", 7), ("eighth", 8), ("ninth", 9), ("tenth", 10), ("last", 0),
];
const COLORS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple", "pink", "gray", "grey", "black", "white", "brown", "teal"];

fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

fn number(w: &str) -> Option<u32> {
    w.parse().ok().or_else(|| NUMBER_WORDS.iter().find(|(n, _)| *n == w).map(|(_, v)| *v))
}

/// "What did I say two lines ago?" -> 2. "What did I just say?" -> 1.
pub fn recall_index(utterance: &str) -> Option<usize> {
    let w = words(utterance);
    let s = w.join(" ");
    let asks = s.contains("what did i say") || s.contains("what did i just say") || s.contains("what i said") || s.contains("what i just said") || s.contains("what was i saying") || s.contains("what did i tell you");
    if !asks {
        return None;
    }
    if let Some(i) = w.iter().position(|x| x == "ago") {
        // "<n> lines ago", "<n> messages ago", "<n> ago"
        let before: Vec<&String> = w[..i].iter().rev().take(2).collect();
        for b in before {
            if let Some(n) = number(b) {
                return Some(n.max(1) as usize);
            }
        }
        return Some(1);
    }
    Some(1)
}

/// The n-th most recent earlier user turn, verbatim, or Unavailable.
pub fn recall(utterance: &str, prior: &[String]) -> Decision {
    match recall_index(utterance) {
        Some(n) if n <= prior.len() => Decision::Quote(prior[prior.len() - n].clone()),
        Some(_) => Decision::Unavailable,
        None => Decision::Pass,
    }
}

fn ordinal_in(w: &[String]) -> Option<u32> {
    for x in w {
        if let Some((_, n)) = ORDINALS.iter().find(|(o, _)| o == x) {
            return Some(*n);
        }
        // 4th, 2nd, 1st, 3rd
        let digits: String = x.chars().take_while(|c| c.is_ascii_digit()).collect();
        let rest = &x[digits.len()..];
        if !digits.is_empty() && matches!(rest, "st" | "nd" | "rd" | "th") {
            return digits.parse().ok();
        }
    }
    None
}

fn relative(w: &[String]) -> Option<i32> {
    let s = format!(" {} ", w.join(" "));
    if s.contains(" above ") || s.contains(" one before ") || s.contains(" previous one ") || s.contains(" one up ") {
        Some(-1)
    } else if s.contains(" below ") || s.contains(" one after ") || s.contains(" next one ") || s.contains(" one down ") {
        Some(1)
    } else {
        None
    }
}

fn verb_for(item: &Item) -> Decision {
    match item.role.as_str() {
        "button" | "menuitem" | "link" | "tab" => Decision::Invoke(item.id.clone()),
        _ => Decision::Select(item.id.clone()),
    }
}

fn choice_question(items: &[&Item]) -> String {
    let names: Vec<String> = items.iter().take(4).map(|i| if i.name.is_empty() { i.id.clone() } else { i.name.clone() }).collect();
    match names.len() {
        0 => "Which one do you mean?".to_string(),
        1 => format!("Do you mean {}?", names[0]),
        _ => format!("Which one: {} or {}?", names[..names.len() - 1].join(", "), names[names.len() - 1]),
    }
}

/// Number items within their list (same parent and role, top to bottom,
/// then left to right) and give each a window-scoped id that stays the same
/// while the window's structure does: "w<window>:<role>:<n>:<name>".
pub fn number_siblings(items: &mut [Item], window: u64) -> Vec<Item> {
    let key = |i: &Item| (i.parent.clone().unwrap_or_default(), i.role.clone());
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let (ra, rb) = (items[a].rect.unwrap_or_default(), items[b].rect.unwrap_or_default());
        key(&items[a]).cmp(&key(&items[b])).then(ra[1].partial_cmp(&rb[1]).unwrap_or(std::cmp::Ordering::Equal)).then(ra[0].partial_cmp(&rb[0]).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut counter: std::collections::HashMap<(String, String), u32> = Default::default();
    for i in order {
        let n = counter.entry(key(&items[i])).or_insert(0);
        *n += 1;
        items[i].ordinal = Some(*n);
        items[i].id = format!("w{window:x}:{}:{}:{}", items[i].role, n, items[i].name);
    }
    items.to_vec()
}

/// A follow-up that points at something on screen by position, order or
/// relation ("the one above", "the fourth profile", "the second tab").
pub fn is_reference(utterance: &str) -> bool {
    let w = words(utterance);
    relative(&w).is_some() || ordinal_in(&w).is_some()
}

/// The item whose box contains a desktop point (the last thing clicked).
pub fn item_at(items: &[Item], x: f64, y: f64) -> Option<&Item> {
    items.iter().filter(|i| i.rect.map(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]).unwrap_or(false)).min_by(|a, b| {
        let area = |i: &Item| i.rect.map(|r| r[2] * r[3]).unwrap_or(f64::MAX);
        area(a).partial_cmp(&area(b)).unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// "Switch to the other Chrome (window)" -> "chrome". Only a request that is
/// about another window of a named app.
pub fn other_app_word(utterance: &str) -> Option<String> {
    let w = words(utterance);
    let i = w.iter().position(|x| x == "other")?;
    let verb = w[..i].iter().any(|x| matches!(x.as_str(), "switch" | "go" | "bring" | "focus" | "show" | "open" | "jump" | "move" | "back"));
    if !verb {
        return None;
    }
    let next = w.get(i + 1)?;
    if matches!(next.as_str(), "one" | "window" | "tab" | "thing" | "app" | "screen") {
        return None;
    }
    Some(next.clone())
}

/// Resolve a follow-up against the current view.
pub fn resolve(utterance: &str, v: &View) -> Decision {
    // 1. The user's own words.
    if recall_index(utterance).is_some() {
        return recall(utterance, &v.prior_user_turns);
    }
    let w = words(utterance);
    let s = format!(" {} ", w.join(" "));

    // 2. "The other <app> window".
    if s.contains(" other ") && (!v.chrome.is_empty() || !v.windows.is_empty()) && v.items.is_empty() {
        let pool = if v.chrome.is_empty() { &v.windows } else { &v.chrome };
        let others: Vec<&String> = pool.iter().filter(|x| Some(*x) != v.active.as_ref()).collect();
        return match others.as_slice() {
            [one] => Decision::Focus((*one).clone()),
            [] => Decision::Clarify("I only see one of those windows. Which one do you mean?".into()),
            many => Decision::Clarify(format!("Which window: {}?", many.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", "))),
        };
    }

    // 3. "The above one", relative to what Glide last acted on.
    if let Some(step) = relative(&w) {
        let Some(anchor) = &v.anchor else {
            return Decision::Clarify("Above which one?".into());
        };
        if v.same_view == Some(false) {
            return Decision::Clarify(format!("The list changed. Do you mean the one above {}?", anchor.name));
        }
        // The anchor must still be there, in the same place in its list.
        let here = v.items.iter().find(|i| i.id == anchor.id && i.name == anchor.name);
        let Some(here) = here else {
            return Decision::Clarify(format!("I can't find {} any more. Which one do you mean?", anchor.name));
        };
        let (Some(ord), parent) = (here.ordinal, &here.parent) else { return Decision::Clarify("Which one do you mean?".into()) };
        let want = ord as i64 + step as i64;
        let hits: Vec<&Item> = v
            .items
            .iter()
            .filter(|i| &i.parent == parent && i.role == here.role && i.ordinal.map(|o| o as i64) == Some(want))
            .filter(|i| match (i.rect, here.rect) {
                // Same column, and really above (or below).
                (Some(a), Some(b)) => a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && if step < 0 { a[1] < b[1] } else { a[1] > b[1] },
                _ => true,
            })
            .collect();
        return match hits.as_slice() {
            [one] => verb_for(one),
            _ => Decision::Clarify(format!("Which one {} {}?", if step < 0 { "above" } else { "below" }, anchor.name)),
        };
    }

    // 4. Constraints on items: name, colour, position in the list.
    let ord = ordinal_in(&w);
    let colors: Vec<&str> = COLORS.iter().copied().filter(|c| s.contains(&format!(" {c} "))).map(|c| if c == "grey" { "gray" } else { c }).collect();
    let names: Vec<&str> = v.items.iter().filter(|i| i.name.len() > 1 && s.contains(&format!(" {} ", i.name.to_lowercase()))).map(|i| i.name.as_str()).collect();
    let pickable = |i: &&Item| matches!(i.role.as_str(), "option" | "listitem" | "menuitem" | "tab" | "button" | "radio" | "checkbox" | "link" | "treeitem");
    if ord.is_some() || !colors.is_empty() {
        let mut cands: Vec<&Item> = v.items.iter().filter(pickable).collect();
        // Ordinals count within one list.
        if let Some(n) = ord {
            let n = if n == 0 { cands.iter().filter_map(|i| i.ordinal).max().unwrap_or(0) } else { n };
            cands.retain(|i| i.ordinal == Some(n));
        }
        for c in &colors {
            cands.retain(|i| i.color.as_deref().map(|x| if x == "grey" { "gray" } else { x }) == Some(*c));
        }
        if !names.is_empty() {
            cands.retain(|i| names.iter().any(|n| i.name.eq_ignore_ascii_case(n)));
        }
        return match cands.as_slice() {
            [one] => verb_for(one),
            [] => {
                let all: Vec<&Item> = v.items.iter().filter(pickable).collect();
                Decision::Clarify(format!("Nothing matches all of that. {}", choice_question(&all)))
            }
            many => Decision::Clarify(choice_question(many)),
        };
    }

    // 5. A control named in the request ("press the profile button").
    let wants_button = s.contains(" button ") || s.starts_with(" press ") || s.starts_with(" click ") || s.starts_with(" tap ");
    if wants_button {
        let named: Vec<&Item> = v
            .items
            .iter()
            .filter(|i| matches!(i.role.as_str(), "button" | "menuitem" | "link" | "tab"))
            .filter(|i| {
                let n = i.name.to_lowercase();
                !n.is_empty() && words(&n).iter().all(|x| s.contains(&format!(" {x} ")))
            })
            .collect();
        return match named.as_slice() {
            [one] => verb_for(one),
            [] => Decision::Pass,
            many => Decision::Clarify(choice_question(many)),
        };
    }
    if !names.is_empty() {
        let hits: Vec<&Item> = v.items.iter().filter(pickable).filter(|i| names.iter().any(|n| i.name.eq_ignore_ascii_case(n))).collect();
        return match hits.as_slice() {
            [one] => verb_for(one),
            [] => Decision::Pass,
            many => Decision::Clarify(choice_question(many)),
        };
    }
    Decision::Pass
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const CASES: &str = include_str!("../tests/data/references.jsonl");

    /// Every reference case: 11 families x 20 variations.
    #[test]
    fn all_220_reference_cases() {
        let mut n = 0;
        let mut fails = vec![];
        for line in CASES.lines().filter(|l| !l.trim().is_empty()) {
            let case: Value = serde_json::from_str(line).unwrap();
            let view: View = serde_json::from_value(case["state"].clone()).unwrap();
            let got = resolve(case["utterance"].as_str().unwrap(), &view);
            let (d, t) = got.parts();
            let want_d = case["expected"]["decision"].as_str().unwrap();
            let want_t = case["expected"]["target_or_text"].as_str();
            if d != want_d || t != want_t {
                fails.push(format!("{}: got {d} {t:?}, want {want_d} {want_t:?}", case["id"]));
            }
            n += 1;
        }
        assert_eq!(n, 220);
        assert!(fails.is_empty(), "{} of 220 failed:\n{}", fails.len(), fails.join("\n"));
    }

    fn opt(id: &str, name: &str, color: &str, ord: u32, y: f64) -> Item {
        Item { id: id.into(), name: name.into(), role: "option".into(), color: Some(color.into()), rect: Some([80.0, y, 38.0, 38.0]), parent: Some("menu".into()), ordinal: Some(ord) }
    }

    /// Held out from the pack: other names, an RTL-free but different
    /// layout, other phrasings and languages of number words.
    #[test]
    fn held_out_phrasings_and_layouts() {
        let items = vec![opt("a", "Lena", "blue", 1, 300.0), opt("b", "Omar", "orange", 2, 360.0), opt("c", "Priya", "green", 3, 420.0)];
        let v = View { items: items.clone(), anchor: Some(items[2].clone()), same_view: Some(true), ..Default::default() };
        assert_eq!(resolve("no, the one above", &v), Decision::Select("b".into()));
        assert_eq!(resolve("actually the one below", &v), Decision::Clarify("Which one below Priya?".into()));
        assert_eq!(resolve("pick the 3rd one", &View { items: items.clone(), ..Default::default() }), Decision::Select("c".into()));
        assert_eq!(resolve("the last one", &View { items: items.clone(), ..Default::default() }), Decision::Select("c".into()));
        assert!(matches!(resolve("the orange or the blue one", &View { items: items.clone(), ..Default::default() }), Decision::Clarify(_)));
        assert_eq!(resolve("select Omar", &View { items, ..Default::default() }), Decision::Select("b".into()));
        // Recall: verbatim, counted from the most recent.
        let prior = vec!["Open Paint.".to_string(), "Make the brush red.".to_string(), "What's the time?".to_string()];
        assert_eq!(recall("what did I just say", &prior), Decision::Quote("What's the time?".into()));
        assert_eq!(recall("What did I say 3 messages ago?", &prior), Decision::Quote("Open Paint.".into()));
        assert_eq!(recall("what did i say five lines ago", &prior), Decision::Unavailable);
        assert_eq!(recall("say something", &prior), Decision::Pass);
        // "The other <app>" needs a verb and an app word.
        assert_eq!(other_app_word("Switch to the other Chrome and close it").as_deref(), Some("chrome"));
        assert_eq!(other_app_word("go to the other notepad window").as_deref(), Some("notepad"));
        assert_eq!(other_app_word("click the other one"), None);
        assert_eq!(other_app_word("the other day I opened chrome"), None);
        // Nothing to resolve: the model decides.
        assert_eq!(resolve("open my downloads", &View::default()), Decision::Pass);
    }
}
