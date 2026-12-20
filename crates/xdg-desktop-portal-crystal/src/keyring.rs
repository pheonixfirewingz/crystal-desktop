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
//! exits when the request ends.

use crystal_sys::fd::OwnedFd;
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::io::{self, Write};
use std::time::Duration;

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
/// closed afterwards so the app sees end of file.
pub fn retrieve(app_id: &str, fd: OwnedFd) -> Outcome {
    match fetch_key(app_id) {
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
fn fetch_key(app_id: &str) -> io::Result<Option<Vec<u8>>> {
    let mut bus = Bus::open(BusKind::Session)?;
    let reply = bus.call_wait(
        SECRETS,
        SERVICE_PATH,
        SERVICE,
        "OpenSession",
        &[Value::str("plain"), Value::variant(Value::str(""))],
        CALL_TIMEOUT,
    )?;
    let session = path_arg(&reply, 1)?;
    let result = key_in_session(&mut bus, &session, app_id);
    let _ = bus.call_no_reply(SECRETS, &session, SESSION, "Close", &[]);
    result
}

fn key_in_session(bus: &mut Bus, session: &str, app_id: &str) -> io::Result<Option<Vec<u8>>> {
    let Some(collection) = default_collection(bus)? else {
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
    if run_prompt(bus, &path_arg(&reply, 1)?)?.is_none() {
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
        let reply = bus.call_wait(
            SECRETS,
            SERVICE_PATH,
            SERVICE,
            "GetSecrets",
            &[object_list([item.clone()]), Value::path(session)],
            CALL_TIMEOUT,
        )?;
        return secret_of(&reply, &item)
            .map(Some)
            .ok_or_else(|| io::Error::other("the keyring returned no secret"));
    }

    let mut key = vec![0; KEY_LEN];
    crystal_sys::random::fill(&mut key)?;
    let reply = bus.call_wait(
        SECRETS,
        &collection,
        COLLECTION,
        "CreateItem",
        &[
            item_properties(app_id),
            secret_struct(session, &key),
            Value::Bool(true),
        ],
        CALL_TIMEOUT,
    );
    let created = match reply {
        Ok(reply) => run_prompt(bus, &path_arg(&reply, 1)?).map(|done| done.is_some()),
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
fn default_collection(bus: &mut Bus) -> io::Result<Option<String>> {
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
    Ok(run_prompt(bus, &path_arg(&reply, 1)?)?
        .and_then(|result| result.as_str().map(str::to_owned))
        .filter(|path| path != "/"))
}

/// Shows a keyring prompt (`/` means none is needed) and waits for the user.
/// Returns the prompt's result, or `None` when it was dismissed.
fn run_prompt(bus: &mut Bus, prompt: &str) -> io::Result<Option<Value>> {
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
    // The prompt waits on the user, so there is no deadline. A keyring that
    // exits closes its side of the bus routing, and the bus reports it.
    loop {
        for message in bus.receive()? {
            if let Some(result) = prompt_completion(&message, prompt) {
                return Ok(result);
            }
        }
        let mut fds = [crystal_sys::poll::PollFd::readable(
            crystal_sys::fd::AsFd::as_fd(bus),
        )];
        crystal_sys::poll::wait(&mut fds, None)?;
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

/// A `(oayays)` secret for a `plain` session.
fn secret_struct(session: &str, key: &[u8]) -> Value {
    Value::Struct(vec![
        Value::path(session),
        Value::bytes(&[]),
        Value::bytes(key),
        Value::str("application/octet-stream"),
    ])
}

/// The value bytes for `item` from a `GetSecrets` reply (`a{o(oayays)}`).
fn secret_of(reply: &Message, item: &str) -> Option<Vec<u8>> {
    reply
        .args
        .first()?
        .entries()
        .iter()
        .find(|(path, _)| path.as_str() == Some(item))
        .and_then(|(_, secret)| secret.fields().get(2)?.as_bytes())
        .filter(|bytes| !bytes.is_empty())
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
            secret_struct("/s/1", &[1, 2]).signature(),
            "(oayays)",
            "plain-session secret"
        );
    }

    #[test]
    fn secrets_are_read_for_the_requested_item_only() {
        let entry = |item: &str, bytes: &[u8]| {
            (
                Value::path(item),
                Value::Struct(vec![
                    Value::path("/s/1"),
                    Value::bytes(&[]),
                    Value::bytes(bytes),
                    Value::str("application/octet-stream"),
                ]),
            )
        };
        let reply = Message {
            kind: Some(Kind::Return),
            args: vec![Value::Dict {
                key: "o".into(),
                value: "(oayays)".into(),
                entries: vec![entry("/i/other", &[9]), entry("/i/app", &[1, 2, 3])],
            }],
            ..Message::default()
        };
        assert_eq!(secret_of(&reply, "/i/app"), Some(vec![1, 2, 3]));
        assert_eq!(secret_of(&reply, "/i/missing"), None);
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
            assert_eq!(retrieve(app_id, writer.into()), Outcome::Delivered);
            let mut key = Vec::new();
            reader.read_to_end(&mut key).unwrap();
            key
        };
        let first = fetch("org.example.First");
        assert_eq!(first.len(), KEY_LEN);
        assert_eq!(fetch("org.example.First"), first);
        assert_ne!(fetch("org.example.Second"), first);
    }

    #[test]
    fn outcomes_map_to_portal_responses() {
        assert_eq!(Outcome::Delivered.response(), 0);
        assert_eq!(Outcome::Cancelled.response(), 1);
        assert_eq!(Outcome::Failed.response(), 2);
    }
}
