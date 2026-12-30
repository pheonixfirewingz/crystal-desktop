use super::*;
use crystal_wayland::a11y::wire::OUTCOME_REFUSED;
use crystal_wayland::a11y::{Rect, TextSelection};

const WINDOW: u64 = 1 << 40;
const OTHER: u64 = (1 << 40) + 1;

fn node(id: u64, role: Role, label: &str) -> A11yNode {
    A11yNode {
        selection: None,
        id,
        role,
        label: label.into(),
        value: None,
        rect: Rect::default(),
        states: StateFlags::NONE,
        actions: ActionFlags::NONE,
        children: Vec::new(),
    }
}

/// A window root holding `nodes` as its direct children.
fn tree(generation: u64, nodes: Vec<A11yNode>) -> A11ySnapshot {
    let mut root = node(0, Role::Window, "");
    root.children = (1..=nodes.len() as u32).collect();
    let mut all = vec![root];
    all.extend(nodes);
    A11ySnapshot {
        generation,
        truncated: false,
        nodes: all,
    }
}

fn with(mut node: A11yNode, states: StateFlags, actions: ActionFlags) -> A11yNode {
    node.states = states;
    node.actions = actions;
    node
}

fn valued(mut node: A11yNode, value: &str) -> A11yNode {
    node.value = Some(value.into());
    node
}

fn spoken(outputs: &[Output]) -> Vec<(&str, bool)> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Speak { text, priority } => {
                Some((text.as_str(), *priority == Priority::Interrupt))
            }
            _ => None,
        })
        .collect()
}

fn snapshot_serial(outputs: &[Output]) -> u32 {
    outputs
        .iter()
        .find_map(|output| match output {
            Output::Snapshot { serial, .. } => Some(*serial),
            _ => None,
        })
        .expect("a snapshot request")
}

/// A reader following `WINDOW` ("Notes", `org.crystal.Beryl`) with `first`
/// delivered.
fn reading(first: A11ySnapshot) -> (Reader, Vec<Output>) {
    let mut reader = Reader::new();
    reader.window(WINDOW, "org.crystal.Beryl", "Notes", false, false);
    let out = reader.focus(WINDOW);
    assert_eq!(
        out[0],
        Output::Subscribe {
            window: WINDOW,
            on: true
        }
    );
    let serial = snapshot_serial(&out);
    let out = reader.snapshot(serial, Some(first));
    (reader, out)
}

/// Delivers `next` after a `changed`.
fn update(reader: &mut Reader, next: A11ySnapshot) -> Vec<Output> {
    let serial = snapshot_serial(&reader.changed(WINDOW));
    reader.snapshot(serial, Some(next))
}

fn form(generation: u64, focused: u64, name: &str) -> A11ySnapshot {
    let focus = |id| {
        if id == focused {
            StateFlags::FOCUSED
        } else {
            StateFlags::NONE
        }
    };
    tree(
        generation,
        vec![
            node(1, Role::Heading, "New note"),
            with(
                valued(node(2, Role::TextField, "Name"), name),
                focus(2),
                ActionFlags::FOCUS,
            ),
            with(
                node(3, Role::Button, "Save"),
                focus(3),
                ActionFlags::ACTIVATE.union(ActionFlags::FOCUS),
            ),
            with(
                node(4, Role::Toggle, "Pin"),
                focus(4),
                ActionFlags::ACTIVATE,
            ),
            node(5, Role::Heading, "History"),
            node(6, Role::Label, "Edited today"),
        ],
    )
}

#[test]
fn focus_moves_and_edits_are_spoken() {
    let (_, out) = reading(form(1, 2, ""));
    assert_eq!(
        spoken(&out),
        [("Notes, Beryl. Name, text field, blank", true)]
    );

    let (mut reader, _) = reading(form(1, 2, "ab"));
    assert_eq!(
        spoken(&update(&mut reader, form(2, 2, "abc"))),
        [("c", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, form(3, 2, "ac"))),
        [("deleted b", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, form(4, 3, "ac"))),
        [("Save, button", true)]
    );
    // Nothing about the focused item changed: silence.
    assert!(spoken(&update(&mut reader, form(5, 3, "ac"))).is_empty());
}

#[test]
fn state_flips_of_the_focused_item_are_spoken() {
    let (mut reader, out) = reading(form(1, 4, ""));
    assert_eq!(spoken(&out), [("Notes, Beryl. Pin, switch, off", true)]);
    let mut on = form(2, 4, "");
    on.nodes[4].states.insert(StateFlags::CHECKED);
    assert_eq!(spoken(&update(&mut reader, on)), [("on", true)]);
}

#[test]
fn secret_fields_are_protected_and_typing_into_them_is_silent() {
    let password = |generation, value: Option<&str>| {
        let mut field = with(
            node(1, Role::TextField, "Password"),
            StateFlags::FOCUSED.union(StateFlags::SECRET),
            ActionFlags::FOCUS,
        );
        field.value = value.map(str::to_owned);
        tree(generation, vec![field])
    };
    let (mut reader, out) = reading(password(1, None));
    assert_eq!(
        spoken(&out),
        [("Notes, Beryl. Password, text field, protected", true)]
    );
    assert!(spoken(&update(&mut reader, password(2, None))).is_empty());
    // Defense in depth: even if a value is present on a secret node, never speak it.
    assert!(spoken(&update(&mut reader, password(3, Some("hunter2")))).is_empty());
}

#[test]
fn caret_speech_handles_out_of_bounds_or_mid_codepoint_offsets() {
    let text = "aé";
    assert_eq!(
        caret_speech(
            text,
            Some(TextSelection {
                anchor: 0,
                caret: 0
            }),
            TextSelection {
                anchor: 0,
                caret: 2
            }
        ),
        None
    );
    assert!(
        caret_speech(
            text,
            Some(TextSelection {
                anchor: 2,
                caret: 2
            }),
            TextSelection {
                anchor: 99,
                caret: 99
            }
        )
        .is_some()
    );
}

#[test]
fn live_regions_queue_their_changes_but_not_their_first_text() {
    let status = |text: &str| {
        tree(
            1,
            vec![
                with(
                    node(1, Role::Button, "Sync"),
                    StateFlags::FOCUSED,
                    ActionFlags::ACTIVATE,
                ),
                with(
                    valued(node(2, Role::Label, ""), text),
                    StateFlags::LIVE,
                    ActionFlags::NONE,
                ),
            ],
        )
    };
    let (mut reader, out) = reading(status("Idle"));
    assert_eq!(spoken(&out), [("Notes, Beryl. Sync, button", true)]);
    assert_eq!(
        spoken(&update(&mut reader, status("Syncing 3 notes"))),
        [("Syncing 3 notes", false)]
    );
    assert!(spoken(&update(&mut reader, status("Syncing 3 notes"))).is_empty());
}

#[test]
fn the_review_cursor_walks_items_and_headings() {
    let (mut reader, _) = reading(form(1, 2, ""));
    assert_eq!(
        spoken(&reader.command(COMMAND_NEXT)),
        [("Save, button", true)]
    );
    assert_eq!(
        spoken(&reader.command(COMMAND_NEXT_HEADING)),
        [("History, heading", true)]
    );
    assert_eq!(
        spoken(&reader.command(COMMAND_NEXT_HEADING)),
        [("No more headings", true)]
    );
    assert_eq!(
        spoken(&reader.command(COMMAND_LAST)),
        [("Edited today", true)]
    );
    assert_eq!(spoken(&reader.command(COMMAND_NEXT)), [("End", true)]);
    assert_eq!(
        spoken(&reader.command(COMMAND_PREVIOUS_HEADING)),
        [("History, heading", true)]
    );
    assert_eq!(
        spoken(&reader.command(COMMAND_FIRST)),
        [("New note, heading", true)]
    );
    assert_eq!(spoken(&reader.command(COMMAND_PREVIOUS)), [("Start", true)]);
    assert_eq!(
        spoken(&reader.command(COMMAND_REPEAT)),
        [("New note, heading", true)]
    );
    assert_eq!(
        spoken(&reader.command(COMMAND_WHERE_AM_I)),
        [("Notes, Beryl. Name, text field, blank", true)]
    );
    assert_eq!(reader.command(COMMAND_STOP), [Output::Stop]);
}

#[test]
fn say_all_reads_from_the_cursor_and_leaves_it_at_the_end() {
    let (mut reader, _) = reading(form(1, 3, ""));
    assert_eq!(
        spoken(&reader.command(COMMAND_SAY_ALL)),
        [(
            "Save, button. Pin, switch, off. History, heading. Edited today",
            true
        )]
    );
    assert_eq!(spoken(&reader.command(COMMAND_NEXT)), [("End", true)]);

    let long = "x".repeat(4000);
    let nodes = (1..=20).map(|id| node(id, Role::Label, &long)).collect();
    let (mut reader, _) = reading(tree(1, nodes));
    let text = match &reader.command(COMMAND_SAY_ALL)[0] {
        Output::Speak { text, .. } => text.clone(),
        other => panic!("{other:?}"),
    };
    assert!(text.len() <= MAX_SAY_ALL_BYTES);
    // It continues from where it stopped.
    assert!(!spoken(&reader.command(COMMAND_SAY_ALL)).is_empty());
}

#[test]
fn actions_carry_the_snapshot_generation_and_refusals_are_spoken() {
    let (mut reader, _) = reading(form(7, 3, ""));
    let out = reader.command(COMMAND_ACTIVATE);
    let Output::Perform {
        serial,
        window,
        node,
        generation,
        action,
    } = out[0].clone()
    else {
        panic!("{out:?}");
    };
    assert_eq!(
        (window, node, generation, action),
        (WINDOW, 3, 7, Action::Activate)
    );
    assert_eq!(
        spoken(&reader.result(serial, OUTCOME_REFUSED)),
        [("Not available", true)]
    );
    // The text field has no activate: it takes focus instead.
    reader.command(COMMAND_FIRST);
    reader.command(COMMAND_NEXT);
    match &reader.command(COMMAND_ACTIVATE)[0] {
        Output::Perform { node, action, .. } => assert_eq!((*node, *action), (2, Action::Focus)),
        other => panic!("{other:?}"),
    }
    // A heading offers nothing.
    reader.command(COMMAND_FIRST);
    assert_eq!(
        spoken(&reader.command(COMMAND_ACTIVATE)),
        [("Cannot focus", true)]
    );
}

#[test]
fn changes_during_a_snapshot_ask_once_more_afterwards() {
    let (mut reader, _) = reading(form(1, 2, ""));
    let serial = snapshot_serial(&reader.changed(WINDOW));
    assert!(reader.changed(WINDOW).is_empty());
    assert!(reader.changed(WINDOW).is_empty());
    let out = reader.snapshot(serial, Some(form(2, 2, "")));
    assert_eq!(
        out.iter()
            .filter(|output| matches!(output, Output::Snapshot { .. }))
            .count(),
        1
    );
    // Changes to windows not being read are ignored.
    assert!(reader.changed(OTHER).is_empty());
    // An answer to an old serial is ignored.
    assert!(reader.snapshot(serial, Some(form(3, 3, ""))).is_empty());
}

#[test]
fn windows_can_be_read_without_moving_focus_and_vanish_cleanly() {
    let (mut reader, _) = reading(form(1, 2, ""));
    reader.window(OTHER, "crystal-onyx", "Terminal", false, false);
    let out = reader.command(COMMAND_NEXT_WINDOW);
    assert!(out.contains(&Output::Subscribe {
        window: WINDOW,
        on: false
    }));
    assert!(out.contains(&Output::Subscribe {
        window: OTHER,
        on: true
    }));
    let serial = snapshot_serial(&out);
    let out = reader.snapshot(
        serial,
        Some(tree(1, vec![node(1, Role::TextArea, "Output")])),
    );
    assert_eq!(spoken(&out), [("Terminal, crystal-onyx", true)]);
    assert!(reader.window_removed(OTHER).is_empty());
    assert_eq!(spoken(&reader.command(COMMAND_NEXT)), [("No window", true)]);
    // Focus returning to the first window introduces it again.
    let out = reader.focus(0);
    assert!(out.is_empty());
    let out = reader.focus(WINDOW);
    let out = reader.snapshot(snapshot_serial(&out), Some(form(2, 3, "")));
    assert_eq!(spoken(&out), [("Notes, Beryl. Save, button", true)]);
}

#[test]
fn window_names_skip_an_app_the_title_already_names() {
    let name = |app_id: &str, title: &str| {
        window_name(&WindowInfo {
            app_id: app_id.into(),
            title: title.into(),
            trusted: false,
        })
    };
    assert_eq!(name("org.crystal.Beryl", "Notes"), "Notes, Beryl");
    assert_eq!(name("beryl", "new 1 — Beryl"), "new 1 — Beryl");
    assert_eq!(name("crystal-onyx", ""), "crystal-onyx");
    assert_eq!(name("", " "), "Untitled window");
    let lock = WindowInfo {
        app_id: "crystal-lock".into(),
        title: "Lock screen".into(),
        trusted: true,
    };
    assert_eq!(window_name(&lock), "Lock screen");
}

#[test]
fn text_edits_are_found_around_common_text() {
    assert_eq!(text_edit("ab", "abc"), ("c", ""));
    assert_eq!(text_edit("abc", "ac"), ("", "b"));
    assert_eq!(text_edit("héllo", "hello"), ("e", "é"));
    assert_eq!(text_edit("", "日本"), ("日本", ""));
    assert_eq!(text_edit("aaa", "aaaa"), ("a", ""));
}

#[test]
fn lists_count_their_items_and_unlabelled_controls_use_their_text() {
    let mut list = node(1, Role::List, "Files");
    list.children = vec![2, 3];
    let mut button = with(
        node(4, Role::Button, ""),
        StateFlags::NONE,
        ActionFlags::ACTIVATE,
    );
    button.children = vec![5];
    let snapshot = A11ySnapshot {
        generation: 1,
        truncated: false,
        nodes: vec![
            {
                let mut root = node(0, Role::Window, "");
                root.children = vec![1, 4];
                root
            },
            list,
            node(2, Role::ListItem, "a.txt"),
            node(3, Role::ListItem, "b.txt"),
            button,
            node(5, Role::Label, "Open"),
        ],
    };
    assert_eq!(
        describe(&snapshot, &snapshot.nodes[1]),
        "Files, list, 2 items"
    );
    assert_eq!(describe(&snapshot, &snapshot.nodes[4]), "button");
    assert_eq!(describe(&snapshot, &snapshot.nodes[5]), "Open");
}

/// A focused text area holding `text` with the caret (or selection) given.
fn document(generation: u64, text: &str, anchor: u32, caret: u32) -> A11ySnapshot {
    let mut body = with(
        valued(node(1, Role::TextArea, "Body"), text),
        StateFlags::FOCUSED,
        ActionFlags::FOCUS,
    );
    body.selection = Some(TextSelection { anchor, caret });
    tree(generation, vec![body])
}

#[test]
fn caret_moves_say_the_character_word_or_line() {
    let text = "Buy milk\nand eggs, then\n\nbread";
    let (mut reader, _) = reading(document(1, text, 0, 0));
    // One character right: the character now after the caret.
    assert_eq!(
        spoken(&update(&mut reader, document(2, text, 1, 1))),
        [("u", true)]
    );
    // A jump within the line: the word.
    assert_eq!(
        spoken(&update(&mut reader, document(3, text, 4, 4))),
        [("milk", true)]
    );
    // Onto the next line: that line.
    assert_eq!(
        spoken(&update(&mut reader, document(4, text, 9, 9))),
        [("and eggs, then", true)]
    );
    // An empty line, then the end of the text.
    assert_eq!(
        spoken(&update(&mut reader, document(5, text, 24, 24))),
        [("blank", true)]
    );
    let end = text.len() as u32;
    assert_eq!(
        spoken(&update(&mut reader, document(6, text, end, end))),
        [("bread", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, document(7, text, end - 1, end - 1))),
        [("d", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, document(8, text, end, end))),
        [("end of line", true)]
    );
}

#[test]
fn selections_say_what_joined_or_left() {
    let text = "Buy milk";
    let (mut reader, _) = reading(document(1, text, 0, 0));
    assert_eq!(
        spoken(&update(&mut reader, document(2, text, 0, 3))),
        [("Buy, selected", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, document(3, text, 0, 4))),
        [("space, selected", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, document(4, text, 0, 1))),
        [("uy , unselected", true)]
    );
    assert_eq!(
        spoken(&update(&mut reader, document(5, text, 1, 1))),
        [("unselected", true)]
    );
    let long = "x".repeat(500);
    let (mut reader, _) = reading(document(1, &long, 0, 0));
    assert_eq!(
        spoken(&update(&mut reader, document(2, &long, 0, 500))),
        [("500 characters, selected", true)]
    );
}

#[test]
fn typing_echo_follows_the_setting() {
    let typed = |echo: Echo| {
        let (mut reader, _) = reading(document(1, "milk", 4, 4));
        reader.set_echo(echo);
        let letter = spoken(&update(&mut reader, document(2, "milks", 5, 5)))
            .into_iter()
            .map(|(text, _)| text.to_owned())
            .collect::<Vec<_>>();
        let space = spoken(&update(&mut reader, document(3, "milks ", 6, 6)))
            .into_iter()
            .map(|(text, _)| text.to_owned())
            .collect::<Vec<_>>();
        let deleted = spoken(&update(&mut reader, document(4, "milks", 5, 5)))
            .into_iter()
            .map(|(text, _)| text.to_owned())
            .collect::<Vec<_>>();
        (letter, space, deleted)
    };
    let (letter, space, deleted) = typed(Echo::Characters);
    assert_eq!(
        (letter, space, deleted),
        (
            vec!["s".to_owned()],
            vec!["space".to_owned()],
            vec!["deleted space".to_owned()]
        )
    );
    let (letter, space, _) = typed(Echo::Words);
    assert!(letter.is_empty());
    assert_eq!(space, ["milks"]);
    let (letter, space, _) = typed(Echo::CharactersAndWords);
    assert_eq!(letter, ["s"]);
    assert_eq!(space, ["milks, space"]);
    let (letter, space, deleted) = typed(Echo::Off);
    assert!(letter.is_empty() && space.is_empty() && deleted.is_empty());
    // A paste is always spoken.
    let (mut reader, _) = reading(document(1, "", 0, 0));
    reader.set_echo(Echo::Off);
    assert_eq!(
        spoken(&update(&mut reader, document(2, "eggs and bread", 14, 14))),
        [("eggs and bread", true)]
    );
}

#[test]
fn word_echo_survives_misaligned_caret_in_multibyte_text() {
    // "é" is 2 bytes; if an untrusted app inserts " " (1 byte) but reports
    // caret = 2 (a valid char boundary, yet `caret - inserted.len() = 1`
    // lands mid-codepoint), word echo must not panic.
    let (mut reader, _) = reading(document(1, "é", 2, 2));
    reader.set_echo(Echo::Words);
    let out = update(&mut reader, document(2, "é ", 2, 2));
    assert!(spoken(&out).is_empty());

    // With the expected caret after the space, word echo speaks "é".
    let (mut reader, _) = reading(document(1, "é", 2, 2));
    reader.set_echo(Echo::Words);
    let out = update(&mut reader, document(2, "é ", 3, 3));
    assert_eq!(spoken(&out), [("é", true)]);
}

fn placed(mut node: A11yNode, x: i32, y: i32, width: u32, height: u32) -> A11yNode {
    node.rect = Rect {
        x,
        y,
        width,
        height,
    };
    node
}

/// A page with a heading, a link, a field, a switch, and a long label, laid
/// out top to bottom, with nothing focused.
fn page(generation: u64) -> A11ySnapshot {
    let mut snapshot = tree(
        generation,
        vec![
            placed(node(1, Role::Heading, "Intro"), 0, 0, 200, 20),
            placed(
                with(
                    node(2, Role::Link, "Read more"),
                    StateFlags::NONE,
                    ActionFlags::ACTIVATE,
                ),
                0,
                20,
                200,
                20,
            ),
            placed(
                with(
                    valued(node(3, Role::TextField, "Name"), "Ada"),
                    StateFlags::NONE,
                    ActionFlags::FOCUS,
                ),
                0,
                40,
                200,
                20,
            ),
            placed(
                with(
                    node(4, Role::Toggle, "Wi-Fi"),
                    StateFlags::NONE,
                    ActionFlags::ACTIVATE,
                ),
                0,
                60,
                200,
                20,
            ),
            placed(node(5, Role::Heading, "Details"), 0, 80, 200, 20),
            placed(node(6, Role::Label, "one two\nthree"), 0, 100, 200, 40),
        ],
    );
    snapshot.nodes[0].rect = Rect {
        x: 0,
        y: 0,
        width: 200,
        height: 140,
    };
    snapshot
}

#[test]
fn the_rotor_moves_by_kind_and_through_text() {
    let (mut reader, _) = reading(page(1));
    let say_of = |out: Vec<Output>| spoken(&out).first().map(|(t, _)| t.to_string());
    // The cursor starts on the first item: the next heading is "Details".
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_DOWN)).as_deref(),
        Some("Details, heading")
    );
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_DOWN)).as_deref(),
        Some("No more headings")
    );
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_NEXT)).as_deref(),
        Some("Links")
    );
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_UP)).as_deref(),
        Some("Read more, link")
    );
    reader.command(COMMAND_ROTOR_NEXT);
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_DOWN)).as_deref(),
        Some("Name, text field, Ada"),
        "form fields"
    );
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_DOWN)).as_deref(),
        Some("Wi-Fi, switch, off")
    );
    // Back to the label, then step through its words and lines.
    reader.command(COMMAND_LAST);
    for _ in 0..4 {
        reader.command(COMMAND_ROTOR_PREVIOUS);
    }
    assert_eq!(reader.rotor, Rotor::Words);
    let words: Vec<_> = (0..4)
        .filter_map(|_| say_of(reader.command(COMMAND_ROTOR_DOWN)))
        .collect();
    assert_eq!(words, ["one", "two", "three", "End"]);
    reader.command(COMMAND_ROTOR_PREVIOUS);
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_UP)).as_deref(),
        Some("three"),
        "lines from the end"
    );
    reader.command(COMMAND_ROTOR_NEXT);
    reader.command(COMMAND_ROTOR_NEXT);
    assert_eq!(
        say_of(reader.command(COMMAND_ROTOR_DOWN)).as_deref(),
        Some("o"),
        "characters"
    );
}

#[test]
fn touch_explores_once_per_item_and_hints_follow() {
    let (mut reader, _) = reading(page(1));
    reader.set_hints(true);
    let out = reader.explore(WINDOW, 10, 65);
    assert_eq!(
        spoken(&out),
        [
            ("Wi-Fi, switch, off", true),
            ("Double-tap to toggle", false)
        ]
    );
    assert_eq!(reader.highlight(), Some((WINDOW, (0, 60, 200, 20))));
    assert!(reader.explore(WINDOW, 50, 70).is_empty(), "same item");
    assert_eq!(
        spoken(&reader.explore(WINDOW, 10, 45)),
        [
            ("Name, text field, Ada", true),
            ("Double-tap to edit", false)
        ]
    );
    // Keys bring back key hints.
    reader.command(COMMAND_REPEAT);
    assert_eq!(
        spoken(&reader.command(COMMAND_PREVIOUS)),
        [
            ("Read more, link", true),
            ("Super+Alt+Enter to open", false)
        ]
    );
    assert!(reader.explore(0, 1, 1).is_empty(), "no window there");

    // A finger on another window starts reading it, and the item under the
    // finger is read once its tree arrives.
    reader.window(OTHER, "org.crystal.Onyx", "Shell", false, false);
    let out = reader.explore(OTHER, 10, 25);
    let serial = snapshot_serial(&out);
    let out = reader.snapshot(serial, Some(page(1)));
    assert_eq!(
        spoken(&out).last().copied(),
        Some(("Double-tap to open", false))
    );
    assert_eq!(reader.highlight(), Some((OTHER, (0, 20, 200, 20))));
}

#[test]
fn the_item_chooser_filters_and_jumps() {
    let (mut reader, _) = reading(page(1));
    let out = reader.command(COMMAND_CHOOSER);
    assert_eq!(out[0], Output::CaptureKeys(true));
    assert!(spoken(&out)[0].0.starts_with("Item chooser, 6 items"));
    let typed = |reader: &mut Reader, text: &str| {
        spoken(&reader.chooser_key(ChooserKey::Text(text.into())))[0]
            .0
            .to_owned()
    };
    assert_eq!(typed(&mut reader, "e"), "Intro, heading, 1 of 5");
    assert_eq!(
        spoken(&reader.chooser_key(ChooserKey::Down))[0].0,
        "Read more, link, 2 of 5"
    );
    assert_eq!(typed(&mut reader, "t"), "Details, heading, 1 of 1");
    assert_eq!(typed(&mut reader, "z"), "No match for etz");
    reader.chooser_key(ChooserKey::Backspace);
    reader.chooser_key(ChooserKey::Backspace);
    for _ in 0..9 {
        reader.chooser_key(ChooserKey::Down);
    }
    let out = reader.chooser_key(ChooserKey::Enter);
    assert_eq!(out[0], Output::CaptureKeys(false));
    assert_eq!(spoken(&out), [("one two\nthree", true)]);
    assert_eq!(reader.highlight(), Some((WINDOW, (0, 100, 200, 40))));
    assert!(reader.chooser_key(ChooserKey::Up).is_empty(), "closed");

    reader.command(COMMAND_CHOOSER);
    assert_eq!(
        reader.chooser_key(ChooserKey::Escape),
        [Output::CaptureKeys(false), say("Closed")]
    );
    reader.command(COMMAND_CHOOSER);
    assert!(reader.keys_ended().is_empty());
    assert!(reader.chooser_key(ChooserKey::Enter).is_empty());
}

#[test]
fn the_curtain_toggles_with_an_announcement() {
    let mut reader = Reader::new();
    assert_eq!(
        reader.command(COMMAND_CURTAIN),
        [Output::Curtain(true), say("Screen curtain on")]
    );
    assert_eq!(
        reader.command(COMMAND_CURTAIN),
        [Output::Curtain(false), say("Screen curtain off")]
    );
}
