//! The picker's characters: emoji from Unicode's `emoji-test.txt`
//! (fully qualified, up to Emoji 15.1, without skin-tone variants), a
//! group of symbols, and the recently used ones. The table is parsed only
//! while the picker is open.

use std::path::PathBuf;

const EMOJI: &str = include_str!("../data/emoji.txt");

/// Recent picks remembered.
pub const MAX_RECENT: usize = 32;

/// Typographic and technical symbols that are not emoji.
const SYMBOLS: &[(&str, &str)] = &[
    ("—", "em dash"),
    ("–", "en dash"),
    ("…", "ellipsis"),
    ("•", "bullet"),
    ("·", "middle dot"),
    ("«", "left guillemet"),
    ("»", "right guillemet"),
    ("“", "left double quote"),
    ("”", "right double quote"),
    ("‘", "left single quote"),
    ("’", "right single quote apostrophe"),
    ("„", "low double quote"),
    ("¡", "inverted exclamation"),
    ("¿", "inverted question"),
    ("§", "section"),
    ("¶", "pilcrow paragraph"),
    ("†", "dagger"),
    ("‡", "double dagger"),
    ("©", "copyright"),
    ("®", "registered"),
    ("™", "trade mark"),
    ("°", "degree"),
    ("′", "prime minute"),
    ("″", "double prime second"),
    ("‰", "per mille"),
    ("±", "plus minus"),
    ("×", "multiply times"),
    ("÷", "divide"),
    ("−", "minus"),
    ("≈", "approximately"),
    ("≠", "not equal"),
    ("≤", "less or equal"),
    ("≥", "greater or equal"),
    ("∞", "infinity"),
    ("√", "square root"),
    ("∑", "sum sigma"),
    ("∏", "product"),
    ("∫", "integral"),
    ("∂", "partial"),
    ("∆", "increment delta"),
    ("∇", "nabla"),
    ("∈", "element of"),
    ("∉", "not element of"),
    ("∩", "intersection"),
    ("∪", "union"),
    ("⊂", "subset"),
    ("∅", "empty set"),
    ("∀", "for all"),
    ("∃", "exists"),
    ("¬", "not"),
    ("∧", "and"),
    ("∨", "or"),
    ("⊕", "circled plus xor"),
    ("½", "one half"),
    ("⅓", "one third"),
    ("¼", "one quarter"),
    ("¾", "three quarters"),
    ("¹", "superscript one"),
    ("²", "superscript two squared"),
    ("³", "superscript three cubed"),
    ("€", "euro"),
    ("£", "pound sterling"),
    ("¥", "yen yuan"),
    ("¢", "cent"),
    ("₹", "rupee"),
    ("₩", "won"),
    ("₽", "ruble"),
    ("₺", "lira"),
    ("₿", "bitcoin"),
    ("←", "left arrow"),
    ("→", "right arrow"),
    ("↑", "up arrow"),
    ("↓", "down arrow"),
    ("↔", "left right arrow"),
    ("↕", "up down arrow"),
    ("⇐", "left double arrow"),
    ("⇒", "right double arrow implies"),
    ("⇔", "double arrow iff"),
    ("↩", "return arrow"),
    ("⌘", "command"),
    ("⌥", "option"),
    ("⇧", "shift"),
    ("⌫", "backspace erase"),
    ("⏎", "return enter"),
    ("✓", "check mark"),
    ("✗", "ballot x cross"),
    ("★", "black star"),
    ("☆", "white star"),
    ("♠", "spade"),
    ("♣", "club"),
    ("♥", "heart suit"),
    ("♦", "diamond suit"),
    ("♪", "eighth note music"),
    ("α", "alpha greek"),
    ("β", "beta greek"),
    ("γ", "gamma greek"),
    ("δ", "delta greek"),
    ("ε", "epsilon greek"),
    ("θ", "theta greek"),
    ("λ", "lambda greek"),
    ("μ", "mu micro greek"),
    ("π", "pi greek"),
    ("σ", "sigma greek"),
    ("φ", "phi greek"),
    ("ω", "omega greek"),
    ("Ω", "omega ohm greek"),
];

/// One pickable character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: &'static str,
    pub name: &'static str,
}

/// One tab of the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: &'static str,
    /// A character standing for the group on its tab.
    pub icon: &'static str,
    pub items: Vec<Item>,
}

/// The emoji groups, then symbols.
pub fn groups() -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for line in EMOJI.lines() {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('>') {
            groups.push(Group {
                name,
                icon: "",
                items: Vec::new(),
            });
            continue;
        }
        let Some((text, name)) = line.split_once('\t') else {
            continue;
        };
        if let Some(group) = groups.last_mut() {
            if group.icon.is_empty() {
                group.icon = text;
            }
            group.items.push(Item { text, name });
        }
    }
    groups.push(Group {
        name: "Text Symbols",
        icon: "Ω",
        items: SYMBOLS
            .iter()
            .map(|&(text, name)| Item { text, name })
            .collect(),
    });
    groups
}

/// The items of `groups` whose name has a word starting with each word of
/// `query` (any order), best first: names starting with the query, then
/// shorter names.
pub fn search(groups: &[Group], query: &str) -> Vec<Item> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let whole = words.join(" ");
    let mut found: Vec<(bool, usize, usize, Item)> = groups
        .iter()
        .flat_map(|group| &group.items)
        .enumerate()
        .filter(|(_, item)| {
            let name = item.name.to_lowercase();
            words.iter().all(|word| {
                name.split(|c: char| !c.is_alphanumeric())
                    .any(|part| part.starts_with(word.as_str()))
            })
        })
        .map(|(order, item)| {
            let name = item.name.to_lowercase();
            (!name.starts_with(&whole), item.name.len(), order, *item)
        })
        .collect();
    found.sort_by_key(|&(not_prefix, len, order, _)| (not_prefix, len, order));
    found.dedup_by(|a, b| a.3.text == b.3.text);
    found.into_iter().map(|(_, _, _, item)| item).collect()
}

/// Where recent picks are kept.
fn recent_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(state.join("crystal").join("emoji-recent"))
}

/// Recent picks, newest first, resolved against `groups` (anything no
/// longer in the table is dropped).
pub fn load_recent(groups: &[Group]) -> Vec<Item> {
    let Some(text) = recent_path().and_then(|path| std::fs::read_to_string(path).ok()) else {
        return Vec::new();
    };
    parse_recent(groups, &text)
}

fn parse_recent(groups: &[Group], text: &str) -> Vec<Item> {
    text.lines()
        .filter_map(|line| {
            groups
                .iter()
                .flat_map(|group| &group.items)
                .find(|item| item.text == line)
                .copied()
        })
        .take(MAX_RECENT)
        .collect()
}

/// Puts `item` first in `recent` and saves the list.
pub fn remember(recent: &mut Vec<Item>, item: Item) {
    recent.retain(|other| other.text != item.text);
    recent.insert(0, item);
    recent.truncate(MAX_RECENT);
    let Some(path) = recent_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = String::new();
    for item in recent.iter() {
        text.push_str(item.text);
        text.push('\n');
    }
    let temporary = path.with_extension("tmp");
    if std::fs::write(&temporary, text).is_ok() {
        let _ = std::fs::rename(&temporary, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_every_group_and_no_skin_tone_variants() {
        let groups = groups();
        let names: Vec<_> = groups.iter().map(|g| g.name).collect();
        assert_eq!(
            names,
            [
                "Smileys & Emotion",
                "People & Body",
                "Animals & Nature",
                "Food & Drink",
                "Travel & Places",
                "Activities",
                "Objects",
                "Symbols",
                "Flags",
                "Text Symbols",
            ]
        );
        let total: usize = groups.iter().map(|g| g.items.len()).sum();
        assert!(total > 1900, "{total}");
        assert_eq!(groups[0].items[0].text, "😀");
        assert_eq!(groups[0].icon, "😀");
        assert!(groups.iter().flat_map(|g| &g.items).all(|item| {
            !item
                .text
                .chars()
                .any(|c| ('\u{1F3FB}'..='\u{1F3FF}').contains(&c))
        }));
        // The keycap with a leading `#` is an emoji, not a group.
        assert!(groups.iter().flat_map(|g| &g.items).any(|i| i.text == "#️⃣"));
    }

    #[test]
    fn search_matches_word_prefixes_best_first() {
        let groups = groups();
        let found = search(&groups, "thumbs");
        assert_eq!(found[0].text, "👍");
        let found = search(&groups, "face grin");
        assert_eq!(found[0].text, "😀");
        assert!(found.iter().all(|i| i.name.contains("grin")));
        assert!(search(&groups, "zzzznothing").is_empty());
        assert!(search(&groups, "  ").is_empty());
        let found = search(&groups, "euro");
        assert!(found.iter().any(|i| i.text == "€"));
        let found = search(&groups, "RIGHT ARROW");
        assert!(found.iter().any(|i| i.text == "→"));
    }

    #[test]
    fn recent_picks_resolve_against_the_table() {
        let groups = groups();
        let recent = parse_recent(&groups, "👍\nnot-an-emoji\n€\n");
        let texts: Vec<_> = recent.iter().map(|i| i.text).collect();
        assert_eq!(texts, ["👍", "€"]);
    }
}
