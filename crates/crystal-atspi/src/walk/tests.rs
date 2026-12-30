use super::*;
use crate::roles::{role, state};

#[derive(Default)]
struct FakeObject {
    role: u32,
    states: Vec<u32>,
    name: String,
    description: String,
    interfaces: Vec<&'static str>,
    children: Vec<String>,
    extents: Option<(i32, i32, i32, i32)>,
    text: Option<String>,
    caret: Option<i32>,
    selection: Option<(i32, i32)>,
    value: Option<f64>,
    n_actions: i32,
}

#[derive(Default)]
struct FakeCaller {
    next_serial: u32,
    calls: Vec<(ConnId, u32, String, String, String, Vec<Value>)>,
    objects: HashMap<(ConnId, String), FakeObject>,
}

impl FakeCaller {
    fn add(&mut self, conn: ConnId, path: &str, obj: FakeObject) {
        self.objects.insert((conn, path.to_owned()), obj);
    }

    fn drain_into(&mut self, walk: &mut Walk, generation: u64) -> Option<Finished> {
        let mut cursor = 0;
        while cursor < self.calls.len() {
            let (conn, serial, path, iface, member, args) = self.calls[cursor].clone();
            cursor += 1;
            let reply = self.answer(conn, serial, &path, &iface, &member, &args);
            if let Some(finished) = walk.reply(self, serial, &reply, generation) {
                return Some(finished);
            }
        }
        None
    }

    fn answer(
        &self,
        conn: ConnId,
        serial: u32,
        path: &str,
        iface: &str,
        member: &str,
        args: &[Value],
    ) -> Message {
        let mut msg = Message {
            kind: Some(Kind::Return),
            serial: serial + 10_000,
            reply_serial: Some(serial),
            ..Message::default()
        };
        let Some(obj) = self.objects.get(&(conn, path.to_owned())) else {
            msg.kind = Some(Kind::Error);
            return msg;
        };
        match (iface, member) {
            (ACCESSIBLE, "GetRole") => msg.args.push(Value::U32(obj.role)),
            (ACCESSIBLE, "GetState") => {
                let mut low = 0u32;
                let mut high = 0u32;
                for &bit in &obj.states {
                    if bit < 32 {
                        low |= 1 << bit;
                    } else if bit < 64 {
                        high |= 1 << (bit - 32);
                    }
                }
                msg.args.push(Value::Array {
                    item: "u".into(),
                    items: vec![Value::U32(low), Value::U32(high)],
                });
            }
            (ACCESSIBLE, "GetInterfaces") => {
                msg.args.push(Value::Array {
                    item: "s".into(),
                    items: obj.interfaces.iter().map(|s| Value::str(*s)).collect(),
                });
            }
            (ACCESSIBLE, "GetChildren") => {
                msg.args.push(Value::Array {
                    item: "(so)".into(),
                    items: obj
                        .children
                        .iter()
                        .map(|c| Value::Struct(vec![Value::str(":1.1"), Value::path(c.as_str())]))
                        .collect(),
                });
            }
            (PROPERTIES, "Get") => {
                let prop = args.get(1).and_then(Value::as_str).unwrap_or("");
                match prop {
                    "Name" => msg.args.push(Value::variant(Value::str(obj.name.clone()))),
                    "Description" => msg
                        .args
                        .push(Value::variant(Value::str(obj.description.clone()))),
                    "CaretOffset" => {
                        if let Some(c) = obj.caret {
                            msg.args.push(Value::variant(Value::I32(c)));
                        } else {
                            msg.kind = Some(Kind::Error);
                        }
                    }
                    "CurrentValue" => {
                        if let Some(v) = obj.value {
                            msg.args.push(Value::variant(Value::F64(v)));
                        } else {
                            msg.kind = Some(Kind::Error);
                        }
                    }
                    "NActions" => msg.args.push(Value::variant(Value::I32(obj.n_actions))),
                    _ => msg.kind = Some(Kind::Error),
                }
            }
            ("org.a11y.atspi.Component", "GetExtents") => {
                if let Some((x, y, w, h)) = obj.extents {
                    msg.args.push(Value::Struct(vec![
                        Value::I32(x),
                        Value::I32(y),
                        Value::I32(w),
                        Value::I32(h),
                    ]));
                } else {
                    msg.kind = Some(Kind::Error);
                }
            }
            ("org.a11y.atspi.Text", "GetText") => {
                msg.args
                    .push(Value::str(obj.text.clone().unwrap_or_default()));
            }
            ("org.a11y.atspi.Text", "GetSelection") => {
                let (s, e) = obj.selection.unwrap_or((0, 0));
                msg.args.push(Value::I32(s));
                msg.args.push(Value::I32(e));
            }
            _ => msg.kind = Some(Kind::Error),
        }
        msg
    }
}

impl Caller for FakeCaller {
    fn call(
        &mut self,
        conn: ConnId,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Option<u32> {
        self.next_serial += 1;
        self.calls.push((
            conn,
            self.next_serial,
            path.to_owned(),
            interface.to_owned(),
            member.to_owned(),
            args.to_vec(),
        ));
        Some(self.next_serial)
    }
}

#[test]
fn locates_matching_frame_folds_wrappers_and_never_reads_passwords() {
    let mut caller = FakeCaller::default();
    let shown = vec![state::ENABLED, state::SENSITIVE, state::SHOWING];
    caller.add(
        1,
        "/root",
        FakeObject {
            role: role::FRAME,
            states: shown.clone(),
            children: vec!["/frame/other".into(), "/frame/main".into()],
            ..FakeObject::default()
        },
    );
    caller.add(
        1,
        "/frame/other",
        FakeObject {
            role: role::FRAME,
            states: shown.clone(),
            name: "Other Window".into(),
            ..FakeObject::default()
        },
    );
    caller.add(
        1,
        "/frame/main",
        FakeObject {
            role: role::FRAME,
            states: vec![state::ENABLED, state::SHOWING, state::ACTIVE],
            name: "Sign In".into(),
            interfaces: vec!["org.a11y.atspi.Component"],
            // Larger than window (800x600) with shadow origin (16, 10).
            extents: Some((0, 0, 832, 620)),
            children: vec![
                "/wrapper".into(),
                "/hidden".into(),
                "/password".into(),
                "/entry".into(),
            ],
            ..FakeObject::default()
        },
    );
    // Single-child unnamed wrapper around a button with an echo label.
    caller.add(
        1,
        "/wrapper",
        FakeObject {
            role: 0, // Group
            states: shown.clone(),
            interfaces: vec!["org.a11y.atspi.Action", "org.a11y.atspi.Component"],
            n_actions: 1,
            children: vec!["/button".into()],
            ..FakeObject::default()
        },
    );
    caller.add(
        1,
        "/button",
        FakeObject {
            role: role::PUSH_BUTTON,
            states: vec![state::ENABLED, state::SHOWING, state::FOCUSABLE],
            name: "Continue".into(),
            interfaces: vec!["org.a11y.atspi.Action", "org.a11y.atspi.Component"],
            n_actions: 1,
            extents: Some((26, 20, 100, 30)),
            children: vec!["/button/echo".into()],
            ..FakeObject::default()
        },
    );
    caller.add(
        1,
        "/button/echo",
        FakeObject {
            role: role::LABEL,
            states: shown.clone(),
            name: "Continue".into(),
            ..FakeObject::default()
        },
    );
    // Hidden subtree must not be walked.
    caller.add(
        1,
        "/hidden",
        FakeObject {
            role: role::PUSH_BUTTON,
            states: vec![state::ENABLED], // no SHOWING
            name: "Hidden".into(),
            children: vec!["/hidden/child".into()],
            ..FakeObject::default()
        },
    );
    caller.add(
        1,
        "/password",
        FakeObject {
            role: role::PASSWORD_TEXT,
            states: vec![
                state::ENABLED,
                state::SHOWING,
                state::EDITABLE,
                state::FOCUSABLE,
            ],
            name: "Password".into(),
            interfaces: vec![
                "org.a11y.atspi.Component",
                "org.a11y.atspi.Text",
                "org.a11y.atspi.EditableText",
            ],
            text: Some("top-secret".into()),
            // Garbage extent reported by unallocated widget must fall back.
            extents: Some((10, 10, 999_999, 20)),
            ..FakeObject::default()
        },
    );
    caller.add(
        1,
        "/entry",
        FakeObject {
            role: role::ENTRY,
            states: vec![
                state::ENABLED,
                state::SHOWING,
                state::EDITABLE,
                state::FOCUSED,
            ],
            name: "User".into(),
            interfaces: vec![
                "org.a11y.atspi.Component",
                "org.a11y.atspi.Text",
                "org.a11y.atspi.EditableText",
            ],
            text: Some("héllo".into()),
            caret: Some(2),
            extents: Some((36, 70, 200, 24)),
            ..FakeObject::default()
        },
    );

    let now = Instant::now();
    let mut walk = Walk::start(
        &mut caller,
        Target {
            window: 7,
            title: "Sign In",
            focused: true,
            geometry: ((16, 10), (800, 600)),
        },
        None,
        &[(1, "/root".into())],
        now,
    );
    let Finished::Tree { snapshot, nodes } = caller.drain_into(&mut walk, 3).expect("finished")
    else {
        panic!("expected a tree");
    };
    assert_eq!(snapshot.generation, 3);
    assert!(!snapshot.truncated);
    assert_eq!(walk.located().unwrap().path, "/frame/main");

    // Wrapper, echo label, and hidden subtree are all omitted.
    let roles: Vec<(Role, &str)> = snapshot
        .nodes
        .iter()
        .map(|n| (n.role, n.label.as_str()))
        .collect();
    assert_eq!(
        roles,
        vec![
            (Role::Window, "Sign In"),
            (Role::Button, "Continue"),
            (Role::TextField, "Password"),
            (Role::TextField, "User"),
        ]
    );
    // Shadow origin (16, 10) subtracted from button's (26, 20) -> (10, 10).
    assert_eq!(
        snapshot.nodes[1].rect,
        Rect {
            x: 10,
            y: 10,
            width: 100,
            height: 30
        }
    );
    // Password is secret, has no value/selection, and GetText was NEVER called on it.
    let pw = &snapshot.nodes[2];
    assert!(pw.states.contains(StateFlags::SECRET));
    assert!(pw.value.is_none());
    assert!(pw.selection.is_none());
    assert_eq!(
        pw.rect,
        Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 600
        }
    );
    assert!(
        !caller
            .calls
            .iter()
            .any(|(_, _, path, _, member, _)| path == "/password" && member == "GetText")
    );
    assert!(
        !caller
            .calls
            .iter()
            .any(|(_, _, path, _, _, _)| path == "/hidden/child")
    );
    // Multibyte UTF-8 caret offset: "héllo", char 2 -> byte 3.
    let entry = &snapshot.nodes[3];
    assert_eq!(entry.value.as_deref(), Some("héllo"));
    assert_eq!(entry.selection, Some(TextSelection::caret(3)));
    assert_eq!(nodes.len(), snapshot.nodes.len());
}

#[test]
fn connection_closed_finishes_walk_without_waiting_for_deadline() {
    let mut caller = FakeCaller::default();
    let now = Instant::now();
    let mut walk = Walk::start(
        &mut caller,
        Target {
            window: 9,
            title: "Gone",
            focused: false,
            geometry: ((0, 0), (400, 300)),
        },
        Some(&Located {
            conn: 4,
            path: "/frame".into(),
        }),
        &[],
        now,
    );
    let finished = walk.connection_closed(&mut caller, 4, 1);
    assert!(matches!(finished, Some(Finished::Nothing)));
}

#[test]
fn node_id_is_stable_and_nonzero() {
    let id = node_id("/org/a11y/atspi/accessible/42");
    assert_ne!(id, 0);
    assert_eq!(id, node_id("/org/a11y/atspi/accessible/42"));
    assert_ne!(id, node_id("/org/a11y/atspi/accessible/43"));
}
