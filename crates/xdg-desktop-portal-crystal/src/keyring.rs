//! Per-application keys for `org.freedesktop.impl.portal.Secret`.
//!
//! A sandboxed app asks the portal for one secret of its own, then encrypts
//! its local credential store with it (libsecret's file backend). The key
//! lives in the user's keyring behind `org.freedesktop.secrets`, whichever
//! daemon provides it. Items carry the attributes gnome-keyring and oo7 use
//! for the same portal, so keys an app already has keep working after a
//! switch to Crystal.
//!
//! Each request runs on a short-lived worker with its own bus connection:
//! the keyring may show an unlock prompt and wait on the user, and the portal
//! thread must keep serving meanwhile. The worker blocks on its socket and
//! a cancel waker, and exits when the request ends: on its own, when the
//! frontend closes the request (the prompt is dismissed), or at
//! [`PROMPT_DEADLINE`].
//!
//! Keys cross the bus encrypted: the worker opens a
//! `dh-ietf1024-sha256-aes128-cbc-pkcs7` session
//! ([`crystal_sys::secret_session`]) and falls back to `plain` only when the
//! keyring answers `NotSupported`.

use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_sys::secret_session::{ALGORITHM, KeyPair, SessionKey};
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::io::{self, Write};
use std::time::{Duration, Instant};

const SECRETS: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SESSION: &str = "org.freedesktop.Secret.Session";
/// The schema gnome-keyring and oo7 store portal keys under.
const SCHEMA: &str = "org.freedesktop.portal.Secret";
/// Bytes in a new application key (gnome-keyring's size too).
pub const KEY_LEN: usize = 64;
/// Calls that never wait on the user.
const CALL_TIMEOUT: Duration = Duration::from_secs(25);
/// Longest a keyring prompt may wait on the user before it is dismissed.
const PROMPT_DEADLINE: Duration = Duration::from_secs(300);

/// How a request ended, as the portal reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Delivered,
    Cancelled,
    Failed,
}

impl Outcome {
    /// The portal `Request` response code.
    pub fn response(self) -> u32 {
        match self {
            Self::Delivered => 0,
            Self::Cancelled => 1,
            Self::Failed => 2,
        }
    }
}

/// Looks up (or creates) `app_id`'s key and writes it to `fd`, which is
/// closed afterwards so the app sees end of file. Waking `cancel` dismisses
/// a keyring prompt that is waiting on the user.
pub fn retrieve(app_id: &str, fd: OwnedFd, cancel: &Waker) -> Outcome {
    match fetch_key(app_id, cancel) {
        Ok(Some(mut key)) => {
            let written = std::fs::File::from(fd).write_all(&key);
            crystal_sys::secret::zeroize(&mut key);
            match written {
                Ok(()) => Outcome::Delivered,
                Err(error) => {
                    eprintln!(
                        "xdg-desktop-portal-crystal: Secret portal: writing {app_id}'s key: {error}"
                    );
                    Outcome::Failed
                }
            }
        }
        Ok(None) => Outcome::Cancelled,
        Err(error) => {
            eprintln!("xdg-desktop-portal-crystal: Secret portal: {app_id}: {error}");
            Outcome::Failed
        }
    }
}

/// The key, or `None` when the user dismissed an unlock prompt.
fn fetch_key(app_id: &str, cancel: &Waker) -> io::Result<Option<Vec<u8>>> {
    let mut bus = Bus::open(BusKind::Session)?;
    let session = open_session(&mut bus)?;
    let result = key_in_session(&mut bus, &session, app_id, cancel);
    let _ = bus.call_no_reply(SECRETS, &session.path, SESSION, "Close", &[]);
    result
}

/// An open transfer session: its object path and, unless the keyring only
/// offered `plain`, the key secrets are encrypted with (zeroed when
/// dropped).
struct Session {
    path: String,
    key: Option<SessionKey>,
}

/// Opens an encrypted session, or a `plain` one when the keyring refuses
/// the algorithm.
fn open_session(bus: &mut Bus) -> io::Result<Session> {
    let pair = KeyPair::generate()?;
    let reply = bus.call_wait(
        SECRETS,
        SERVICE_PATH,
        SERVICE,
        "OpenSession",
        &[
            Value::str(ALGORITHM),
            Value::variant(Value::bytes(pair.public_key())),
        ],
        CALL_TIMEOUT,
    );
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            drop(pair);
            let reply = bus.call_wait(
                SECRETS,
                SERVICE_PATH,
                SERVICE,
                "OpenSession",
                &[Value::str("plain"), Value::variant(Value::str(""))],
                CALL_TIMEOUT,
            )?;
            return Ok(Session {
                path: path_arg(&reply, 1)?,
                key: None,
            });
        }
        Err(error) => return Err(error),
    };
    let path = path_arg(&reply, 1)?;
    let derived = reply
        .args
        .first()
        .and_then(Value::as_byte_slice)
        .ok_or_else(|| io::Error::other("the keyring sent no session key"))
        .and_then(|peer| pair.derive(peer));
    match derived {
        Ok(key) => Ok(Session {
            path,
            key: Some(key),
        }),
        Err(error) => {
            let _ = bus.call_no_reply(SECRETS, &path, SESSION, "Close", &[]);
            Err(error)
        }
    }
}

fn key_in_session(
    bus: &mut Bus,
    session: &Session,
    app_id: &str,
    cancel: &Waker,
) -> io::Result<Option<Vec<u8>>> {
    let Some(collection) = default_collection(bus, cancel)? else {
        return Ok(None);
    };
    let reply = bus.call_wait(
        SECRETS,
        SERVICE_PATH,
        SERVICE,
        "Unlock",
        &[object_list([collection.clone()])],
        CALL_TIMEOUT,
    )?;
    if run_prompt(bus, &path_arg(&reply, 1)?, cancel)?.is_none() {
        return Ok(None);
    }

    let reply = bus.call_wait(
        SECRETS,
        &collection,
        COLLECTION,
        "SearchItems",
        &[attributes(app_id)],
        CALL_TIMEOUT,
    )?;
    if let Some(item) = reply.args.first().and_then(|a| a.items().first()) {
        let item = item.as_str().unwrap_or_default().to_owned();
        let mut reply = bus.call_wait(
            SECRETS,
            SERVICE_PATH,
            SERVICE,
            "GetSecrets",
            &[object_list([item.clone()]), Value::path(&session.path)],
            CALL_TIMEOUT,
        )?;
        return secret_of(&mut reply, &item, session).map(Some);
    }

    let mut key = vec![0; KEY_LEN];
    crystal_sys::random::fill(&mut key)?;
    let mut args = match secret_struct(session, &key) {
        Ok(secret) => [item_properties(app_id), secret, Value::Bool(true)],
        Err(error) => {
            crystal_sys::secret::zeroize(&mut key);
            return Err(error);
        }
    };
    // The encoded call is wiped once sent; a plain session's copy in
    // `args` is wiped here.
    let reply = bus.call_wait_secret(
        SECRETS,
        &collection,
        COLLECTION,
        "CreateItem",
        &args,
        CALL_TIMEOUT,
    );
    wipe_secret_value(&mut args[1]);
    let created = match reply {
        Ok(reply) => run_prompt(bus, &path_arg(&reply, 1)?, cancel).map(|done| done.is_some()),
        Err(error) => Err(error),
    };
    match created {
        Ok(true) => Ok(Some(key)),
        Ok(false) => {
            crystal_sys::secret::zeroize(&mut key);
            Ok(None)
        }
        Err(error) => {
            crystal_sys::secret::zeroize(&mut key);
            Err(error)
        }
    }
}

/// The `default` alias, creating the login collection when the keyring has
/// none yet. `None` when the user dismissed the creation prompt.
fn default_collection(bus: &mut Bus, cancel: &Waker) -> io::Result<Option<String>> {
    let reply = bus.call_wait(
        SECRETS,
        SERVICE_PATH,
        SERVICE,
        "ReadAlias",
        &[Value::str("default")],
        CALL_TIMEOUT,
    )?;
    let path = path_arg(&reply, 0)?;
    if path != "/" {
        return Ok(Some(path));
    }
    let reply = bus.call_wait(
        SECRETS,
        SERVICE_PATH,
        SERVICE,
        "CreateCollection",
        &[
            Value::properties([(
                "org.freedesktop.Secret.Collection.Label",
                Value::str("Login"),
            )]),
            Value::str("default"),
        ],
        CALL_TIMEOUT,
    )?;
    let created = path_arg(&reply, 0)?;
    if created != "/" {
        return Ok(Some(created));
    }
    Ok(run_prompt(bus, &path_arg(&reply, 1)?, cancel)?
        .and_then(|result| result.as_str().map(str::to_owned))
        .filter(|path| path != "/"))
}

/// Shows a keyring prompt (`/` means none is needed) and waits for the user.
/// Returns the prompt's result, or `None` when it was dismissed: by the
/// user, by waking `cancel`, or at [`PROMPT_DEADLINE`].
fn run_prompt(bus: &mut Bus, prompt: &str, cancel: &Waker) -> io::Result<Option<Value>> {
    if prompt == "/" {
        return Ok(Some(Value::str("")));
    }
    bus.add_match(&format!(
        "type='signal',sender='{SECRETS}',interface='{PROMPT}',member='Completed',path='{prompt}'"
    ))?;
    bus.call_wait(
        SECRETS,
        prompt,
        PROMPT,
        "Prompt",
        &[Value::str("")],
        CALL_TIMEOUT,
    )?;
    // The prompt waits on the user; the request's end or the deadline
    // dismisses it, so the worker and its connection never outlive it.
    let deadline = Instant::now() + PROMPT_DEADLINE;
    loop {
        for message in bus.receive()? {
            if let Some(result) = prompt_completion(&message, prompt) {
                return Ok(result);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let cancelled = {
            let mut fds = [
                PollFd::readable(bus.as_fd()),
                PollFd::readable(cancel.as_fd()),
            ];
            crystal_sys::poll::wait(&mut fds, Some(left))?;
            fds[1].is_ready()
        };
        if cancelled || left.is_zero() {
            let _ = bus.call_no_reply(SECRETS, prompt, PROMPT, "Dismiss", &[]);
            return Ok(None);
        }
    }
}

/// `Some(result)` for the prompt's `Completed` signal: `Some(None)` when
/// dismissed, `Some(Some(value))` when done.
fn prompt_completion(message: &Message, prompt: &str) -> Option<Option<Value>> {
    if !message.is_signal(PROMPT, "Completed") || message.path != prompt {
        return None;
    }
    let dismissed = message
        .args
        .first()
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Some((!dismissed).then(|| {
        message
            .args
            .get(1)
            .map(|v| v.unvariant().clone())
            .unwrap_or(Value::str(""))
    }))
}

fn attributes(app_id: &str) -> Value {
    Value::Dict {
        key: "s".into(),
        value: "s".into(),
        entries: vec![
            (Value::str("app_id"), Value::str(app_id)),
            (Value::str("xdg:schema"), Value::str(SCHEMA)),
        ],
    }
}

fn item_properties(app_id: &str) -> Value {
    Value::properties([
        (
            "org.freedesktop.Secret.Item.Label",
            Value::str(format!("Application key for {app_id}")),
        ),
        ("org.freedesktop.Secret.Item.Attributes", attributes(app_id)),
    ])
}

/// A `(oayays)` secret holding `key`: its IV and ciphertext in an
/// encrypted session, the key itself in a `plain` one.
fn secret_struct(session: &Session, key: &[u8]) -> io::Result<Value> {
    let (parameters, value) = match &session.key {
        Some(session_key) => {
            let sealed = session_key.encrypt(key)?;
            (sealed.iv.to_vec(), sealed.ciphertext)
        }
        None => (Vec::new(), key.to_vec()),
    };
    Ok(Value::Struct(vec![
        Value::path(&session.path),
        Value::Bytes(parameters),
        Value::Bytes(value),
        Value::str("application/octet-stream"),
    ]))
}

/// Zeroes the value bytes of a `(oayays)` secret.
fn wipe_secret_value(secret: &mut Value) {
    if let Value::Struct(fields) = secret
        && let Some(Value::Bytes(bytes)) = fields.get_mut(2)
    {
        crystal_sys::secret::zeroize(bytes);
    }
}

/// The secret for `item` from a `GetSecrets` reply (`a{o(oayays)}`),
/// decrypted in an encrypted session. A `plain` reply's copy of it is
/// wiped.
fn secret_of(reply: &mut Message, item: &str, session: &Session) -> io::Result<Vec<u8>> {
    let missing = || io::Error::other("the keyring returned no secret");
    let Some(Value::Dict { entries, .. }) = reply.args.first_mut() else {
        return Err(missing());
    };
    let secret = entries
        .iter_mut()
        .find(|(path, _)| path.as_str() == Some(item))
        .map(|(_, secret)| secret)
        .ok_or_else(missing)?;
    let fields = secret.fields();
    let bytes = match &session.key {
        Some(session_key) => {
            let iv = fields.get(1).and_then(Value::as_byte_slice);
            let ciphertext = fields.get(2).and_then(Value::as_byte_slice);
            let (Some(iv), Some(ciphertext)) = (iv, ciphertext) else {
                return Err(missing());
            };
            session_key.decrypt(iv, ciphertext)?
        }
        None => {
            let bytes = fields.get(2).and_then(Value::as_bytes);
            wipe_secret_value(secret);
            bytes.ok_or_else(missing)?
        }
    };
    if bytes.is_empty() {
        return Err(missing());
    }
    Ok(bytes)
}

fn object_list(paths: impl IntoIterator<Item = String>) -> Value {
    Value::Array {
        item: "o".into(),
        items: paths.into_iter().map(Value::path).collect(),
    }
}

fn path_arg(reply: &Message, index: usize) -> io::Result<String> {
    if reply.kind == Some(Kind::Error) {
        return Err(crystal_ui::dbus::error_of(reply));
    }
    reply
        .args
        .get(index)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("unexpected keyring reply"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(path: &str, args: Vec<Value>) -> Message {
        Message {
            kind: Some(Kind::Signal),
            path: path.into(),
            interface: PROMPT.into(),
            member: "Completed".into(),
            args,
            ..Message::default()
        }
    }

    #[test]
    fn items_use_the_shared_portal_schema() {
        let props = item_properties("org.example.App");
        assert_eq!(
            props
                .get("org.freedesktop.Secret.Item.Label")
                .and_then(Value::as_str),
            Some("Application key for org.example.App")
        );
        let attrs = props.get("org.freedesktop.Secret.Item.Attributes").unwrap();
        assert_eq!(attrs.signature(), "a{ss}");
        let pairs: Vec<_> = attrs
            .entries()
            .iter()
            .map(|(k, v)| (k.as_str().unwrap(), v.as_str().unwrap()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("app_id", "org.example.App"),
                ("xdg:schema", "org.freedesktop.portal.Secret")
            ]
        );
        assert_eq!(
            secret_struct(&plain(), &[1, 2]).unwrap().signature(),
            "(oayays)",
            "plain-session secret"
        );
    }

    fn plain() -> Session {
        Session {
            path: "/s/1".into(),
            key: None,
        }
    }

    fn reply_with(entries: Vec<(Value, Value)>) -> Message {
        Message {
            kind: Some(Kind::Return),
            args: vec![Value::Dict {
                key: "o".into(),
                value: "(oayays)".into(),
                entries,
            }],
            ..Message::default()
        }
    }

    fn secret(parameters: &[u8], value: &[u8]) -> Value {
        Value::Struct(vec![
            Value::path("/s/1"),
            Value::bytes(parameters),
            Value::bytes(value),
            Value::str("application/octet-stream"),
        ])
    }

    #[test]
    fn plain_secrets_are_read_for_the_requested_item_only_then_wiped() {
        let mut reply = reply_with(vec![
            (Value::path("/i/other"), secret(&[], &[9])),
            (Value::path("/i/app"), secret(&[], &[1, 2, 3])),
        ]);
        assert_eq!(
            secret_of(&mut reply, "/i/app", &plain()).unwrap(),
            [1, 2, 3]
        );
        assert_eq!(
            reply.args[0].entries()[1].1.fields()[2].as_byte_slice(),
            Some(&[0, 0, 0][..]),
            "the reply's copy is wiped"
        );
        assert!(secret_of(&mut reply, "/i/missing", &plain()).is_err());
    }

    /// Both ends of an encrypted session as the portal and a keyring run
    /// it: the portal's `CreateItem` secret opens with the keyring's key,
    /// and a `GetSecrets` reply sealed by the keyring opens with the
    /// portal's.
    #[test]
    fn encrypted_sessions_carry_secrets_both_ways() {
        let portal = KeyPair::generate().unwrap();
        let keyring = KeyPair::generate().unwrap();
        let portal_public = portal.public_key().to_vec();
        let session = Session {
            path: "/s/1".into(),
            key: Some(portal.derive(keyring.public_key()).unwrap()),
        };
        let keyring_key = keyring.derive(&portal_public).unwrap();

        let key = [0x5a; KEY_LEN];
        let mut created = secret_struct(&session, &key).unwrap();
        assert_eq!(created.signature(), "(oayays)");
        let fields = created.fields();
        let (iv, ciphertext) = (
            fields[1].as_byte_slice().unwrap(),
            fields[2].as_byte_slice().unwrap(),
        );
        assert_eq!(iv.len(), 16);
        assert_eq!(ciphertext.len(), KEY_LEN + 16, "PKCS#7 adds a block");
        assert_ne!(ciphertext[..KEY_LEN], key, "the key never travels in clear");
        assert_eq!(keyring_key.decrypt(iv, ciphertext).unwrap(), key);
        wipe_secret_value(&mut created);
        assert!(
            created.fields()[2]
                .as_byte_slice()
                .unwrap()
                .iter()
                .all(|&b| b == 0)
        );

        let sealed = keyring_key.encrypt(b"stored key").unwrap();
        let mut reply = reply_with(vec![(
            Value::path("/i/app"),
            secret(&sealed.iv, &sealed.ciphertext),
        )]);
        assert_eq!(
            secret_of(&mut reply, "/i/app", &session).unwrap(),
            b"stored key"
        );
        // A secret sealed under another session's key does not open.
        let stranger = KeyPair::generate().unwrap();
        let other = KeyPair::generate()
            .unwrap()
            .derive(stranger.public_key())
            .unwrap();
        let foreign = other.encrypt(b"stored key").unwrap();
        let mut reply = reply_with(vec![(
            Value::path("/i/app"),
            secret(&foreign.iv, &foreign.ciphertext),
        )]);
        // (Its padding may still check out by chance: compare the text.)
        assert_ne!(
            secret_of(&mut reply, "/i/app", &session).ok().as_deref(),
            Some(&b"stored key"[..])
        );
    }

    #[test]
    fn prompts_complete_only_on_their_own_signal() {
        let done = signal(
            "/p/1",
            vec![Value::Bool(false), Value::variant(Value::path("/c/login"))],
        );
        assert_eq!(prompt_completion(&done, "/p/2"), None);
        assert_eq!(
            prompt_completion(&done, "/p/1"),
            Some(Some(Value::path("/c/login")))
        );
        let dismissed = signal(
            "/p/1",
            vec![Value::Bool(true), Value::variant(Value::str(""))],
        );
        assert_eq!(prompt_completion(&dismissed, "/p/1"), Some(None));
    }

    /// Run inside a throwaway session with an unlocked keyring, e.g.
    /// `HOME=$(mktemp -d) dbus-run-session -- sh -c 'echo -n x |
    /// gnome-keyring-daemon --unlock --components=secrets >/dev/null &&
    /// cargo test -p xdg-desktop-portal-crystal keyring -- --ignored'`.
    #[test]
    #[ignore = "needs a disposable org.freedesktop.secrets session"]
    fn live_keys_are_created_once_then_returned() {
        use std::io::Read;
        let fetch = |app_id: &str| {
            let (mut reader, writer) = std::io::pipe().unwrap();
            assert_eq!(
                retrieve(app_id, writer.into(), &Waker::new().unwrap()),
                Outcome::Delivered
            );
            let mut key = Vec::new();
            reader.read_to_end(&mut key).unwrap();
            key
        };
        let first = fetch("org.example.First");
        assert_eq!(first.len(), KEY_LEN);
        assert_eq!(fetch("org.example.First"), first);
        assert_ne!(fetch("org.example.Second"), first);
    }
}
