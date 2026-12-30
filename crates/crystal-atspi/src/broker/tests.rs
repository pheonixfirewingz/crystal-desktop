use super::*;
use crystal_sys::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_socket() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "crystal-atspi-broker-test-{}-{n}.sock",
        std::process::id()
    ))
}

struct TestBroker {
    broker: Broker,
    path: PathBuf,
    serial: u32,
}

impl TestBroker {
    fn new() -> Self {
        let path = temp_socket();
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (probe_a, probe_b) = UnixStream::pair().unwrap();
        let uid = crystal_sys::net::peer_uid(&probe_a).unwrap();
        drop((probe_a, probe_b));
        let mut broker = Broker::new(uid);
        broker.set_listener(listener);
        Self {
            broker,
            path,
            serial: 0,
        }
    }

    fn connect(&mut self) -> (ConnId, UnixStream) {
        let stream = UnixStream::connect(&self.path).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        self.broker.accept();
        let id = *self
            .broker
            .conns
            .keys()
            .max()
            .expect("broker accepted connection");
        (id, stream)
    }

    fn auth_and_hello(&mut self) -> (ConnId, UnixStream, String) {
        let (id, mut stream) = self.connect();
        let uid_hex: String = self
            .broker
            .uid
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        stream
            .write_all(format!("\0AUTH EXTERNAL {uid_hex}\r\n").as_bytes())
            .unwrap();
        self.broker.readable(id);
        let mut buf = [0u8; 128];
        let n = stream.read(&mut buf).unwrap();
        assert!(
            std::str::from_utf8(&buf[..n]).unwrap().starts_with("OK "),
            "unexpected auth reply: {:?}",
            &buf[..n]
        );
        stream.write_all(b"BEGIN\r\n").unwrap();
        self.broker.readable(id);

        let reply = self.call(
            (id, &mut stream),
            (DBUS, "/org/freedesktop/DBus", DBUS, "Hello"),
            &[],
        );
        assert_eq!(reply.kind, Some(Kind::Return));
        let unique = reply.args[0].as_str().unwrap().to_owned();
        // Drain NameAcquired signal that follows Hello.
        let acquired = read_dbus_message(&mut stream);
        assert_eq!(acquired.kind, Some(Kind::Signal));
        assert_eq!(acquired.member, "NameAcquired");
        (id, stream, unique)
    }

    fn call(
        &mut self,
        (id, stream): (ConnId, &mut UnixStream),
        (dest, path, iface, member): (&str, &str, &str, &str),
        args: &[Value],
    ) -> Message {
        self.serial += 1;
        let fields = vec![
            (1, Value::path(path)),
            (2, Value::str(iface)),
            (3, Value::str(member)),
            (6, Value::str(dest)),
        ];
        let bytes = wire::encode(Kind::Call, 0, self.serial, fields, args);
        stream.write_all(&bytes).unwrap();
        self.broker.readable(id);
        read_dbus_message(stream)
    }
}

impl Drop for TestBroker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn read_dbus_message(stream: &mut UnixStream) -> Message {
    let mut header = [0u8; 16];
    stream.read_exact(&mut header).unwrap();
    let len = wire::frame_length(&header)
        .unwrap()
        .expect("16-byte D-Bus header has known frame length");
    let mut buf = vec![0u8; len];
    buf[..16].copy_from_slice(&header);
    stream.read_exact(&mut buf[16..]).unwrap();
    wire::decode(&buf).unwrap()
}

#[test]
fn sasl_auth_requires_valid_external_before_begin() {
    let mut phase = Phase::Auth {
        waiting_data: false,
        authed: false,
    };
    assert_eq!(
        auth_line(&mut phase, "BEGIN", 1000, "abcd"),
        Some("ERROR not authenticated\r\n".into())
    );
    assert!(matches!(phase, Phase::Auth { authed: false, .. }));

    // Wrong uid rejected.
    let wrong_hex: String = "9999".bytes().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        auth_line(
            &mut phase,
            &format!("AUTH EXTERNAL {wrong_hex}"),
            1000,
            "abcd"
        ),
        Some("REJECTED EXTERNAL\r\n".into())
    );
    // Two-step AUTH EXTERNAL + DATA succeeds.
    assert_eq!(
        auth_line(&mut phase, "AUTH EXTERNAL", 1000, "abcd"),
        Some("DATA\r\n".into())
    );
    let ok_hex: String = "1000".bytes().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        auth_line(&mut phase, &format!("DATA {ok_hex}"), 1000, "abcd"),
        Some("OK abcd\r\n".into())
    );
    assert_eq!(
        auth_line(&mut phase, "NEGOTIATE_UNIX_FD", 1000, "abcd"),
        Some("ERROR fd passing is not supported\r\n".into())
    );
    assert_eq!(auth_line(&mut phase, "BEGIN", 1000, "abcd"), None);
    assert!(matches!(phase, Phase::Running));
}

#[test]
fn apps_are_strictly_isolated_from_each_other() {
    let mut tb = TestBroker::new();
    let (id_a, mut app_a, name_a) = tb.auth_and_hello();
    let (id_b, mut app_b, name_b) = tb.auth_and_hello();
    assert_ne!(name_a, name_b);

    // App A acquires a well-known name and embeds a root.
    let req = tb.call(
        (id_a, &mut app_a),
        (DBUS, "/org/freedesktop/DBus", DBUS, "RequestName"),
        &[Value::str("org.example.AppA"), Value::U32(0)],
    );
    assert_eq!(req.args[0].as_u32(), Some(1));
    let embed = tb.call(
        (id_a, &mut app_a),
        (REGISTRY, ROOT_PATH, "org.a11y.atspi.Socket", "Embed"),
        &[Value::Struct(vec![
            Value::str(":1.999"), // forged bus name must be ignored
            Value::path("/org/a11y/atspi/accessible/root"),
        ])],
    );
    assert_eq!(embed.kind, Some(Kind::Return));
    let roots = tb.broker.roots();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].0, id_a);
    assert_eq!(roots[0].2, name_a);

    // App B cannot see App A's unique or well-known names.
    let list = tb.call(
        (id_b, &mut app_b),
        (DBUS, "/org/freedesktop/DBus", DBUS, "ListNames"),
        &[],
    );
    let names: Vec<&str> = list.args[0]
        .items()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(names.contains(&name_b.as_str()));
    assert!(!names.contains(&name_a.as_str()));
    assert!(!names.contains(&"org.example.AppA"));

    for target in [&name_a, &"org.example.AppA".to_owned()] {
        let has = tb.call(
            (id_b, &mut app_b),
            (DBUS, "/org/freedesktop/DBus", DBUS, "NameHasOwner"),
            &[Value::str(target.as_str())],
        );
        assert_eq!(has.args[0].as_bool(), Some(false));

        let owner = tb.call(
            (id_b, &mut app_b),
            (DBUS, "/org/freedesktop/DBus", DBUS, "GetNameOwner"),
            &[Value::str(target.as_str())],
        );
        assert_eq!(owner.kind, Some(Kind::Error));
        assert_eq!(
            owner.error_name,
            "org.freedesktop.DBus.Error.NameHasNoOwner"
        );

        let pid = tb.call(
            (id_b, &mut app_b),
            (
                DBUS,
                "/org/freedesktop/DBus",
                DBUS,
                "GetConnectionUnixProcessID",
            ),
            &[Value::str(target.as_str())],
        );
        assert_eq!(pid.kind, Some(Kind::Error));
        assert_eq!(pid.error_name, "org.freedesktop.DBus.Error.NameHasNoOwner");
    }

    // App B cannot call App A directly.
    let cross = tb.call(
        (id_b, &mut app_b),
        (
            &name_a,
            "/org/a11y/atspi/accessible/root",
            "org.a11y.atspi.Accessible",
            "GetChildren",
        ),
        &[],
    );
    assert_eq!(cross.kind, Some(Kind::Error));
    assert_eq!(cross.error_name, "org.freedesktop.DBus.Error.AccessDenied");

    // App B cannot register as an AT-SPI event listener or enumerate registry children.
    let reg = tb.call(
        (id_b, &mut app_b),
        (REGISTRY, REGISTRY_PATH, REGISTRY, "RegisterEvent"),
        &[Value::str("object:state-changed")],
    );
    assert_eq!(reg.kind, Some(Kind::Error));
    assert_eq!(reg.error_name, "org.freedesktop.DBus.Error.AccessDenied");

    let children = tb.call(
        (id_b, &mut app_b),
        (
            REGISTRY,
            ROOT_PATH,
            "org.a11y.atspi.Accessible",
            "GetChildren",
        ),
        &[],
    );
    assert_eq!(children.kind, Some(Kind::Error));
    assert_eq!(
        children.error_name,
        "org.freedesktop.DBus.Error.UnknownMethod"
    );

    // Signals from App A reach only the bridge (`Incoming::Event`), never App B.
    let sig_fields = vec![
        (1, Value::path("/org/a11y/atspi/accessible/1")),
        (2, Value::str("org.a11y.atspi.Event.Object")),
        (3, Value::str("StateChanged")),
    ];
    let sig_bytes = wire::encode(Kind::Signal, wire::NO_REPLY_EXPECTED, 99, sig_fields, &[]);
    app_a.write_all(&sig_bytes).unwrap();
    tb.broker.readable(id_a);
    let incoming = tb.broker.take_incoming();
    assert!(matches!(incoming.as_slice(), [Incoming::Event(c)] if *c == id_a));
    app_b.set_nonblocking(true).unwrap();
    let mut probe = [0u8; 16];
    assert_eq!(
        app_b.read(&mut probe).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn registry_events_and_unembed_work() {
    let mut tb = TestBroker::new();
    let (id, mut app, _) = tb.auth_and_hello();

    // Unembed clears root.
    let _ = tb.call(
        (id, &mut app),
        (REGISTRY, ROOT_PATH, "org.a11y.atspi.Socket", "Embed"),
        &[Value::Struct(vec![Value::str(""), Value::path("/root")])],
    );
    assert_eq!(tb.broker.roots().len(), 1);
    let _ = tb.call(
        (id, &mut app),
        (REGISTRY, ROOT_PATH, "org.a11y.atspi.Socket", "Unembed"),
        &[],
    );
    assert!(tb.broker.roots().is_empty());

    // set_events announces registrations and deregistrations.
    tb.broker.set_events(&["object:state-changed"]);
    let msg = read_dbus_message(&mut app);
    assert_eq!(msg.kind, Some(Kind::Signal));
    assert_eq!(msg.member, "EventListenerRegistered");
    assert_eq!(msg.args[1].as_str(), Some("object:state-changed"));

    tb.broker.set_events(&[]);
    let msg = read_dbus_message(&mut app);
    assert_eq!(msg.kind, Some(Kind::Signal));
    assert_eq!(msg.member, "EventListenerDeregistered");
    assert_eq!(msg.args[1].as_str(), Some("object:state-changed"));
}
