//! Reads the subset of Wayland protocol XML that Crystal's protocols use:
//! interfaces with their versions, and requests and events in opcode order
//! with the number of descriptors each carries.
//!
//! Tests across the workspace use it to pin hand-written opcodes to
//! `protocols/*.xml`. It is not a general XML parser: comments are skipped,
//! but CDATA, entities in names, and `>` inside attribute values are not
//! supported.

use std::borrow::Cow;
use std::fmt::{self, Write as _};

/// One `<interface>` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub version: u32,
    /// Requests in opcode order.
    pub requests: Vec<Message>,
    /// Events in opcode order.
    pub events: Vec<Message>,
}

/// One `<request>` or `<event>` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub name: String,
    /// Arguments of `type="fd"`: the descriptors the message carries.
    pub fd_count: usize,
}

/// Why [`parse`] rejected a protocol file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// An `<interface` tag or element is not closed.
    UnterminatedInterface,
    /// An `<interface>` has no `name` attribute.
    MissingInterfaceName,
    /// An `<interface>` has no `version` attribute.
    MissingVersion { interface: String },
    /// An `<interface>`'s `version` is not a `u32`.
    InvalidVersion { interface: String, value: String },
    /// A `<request>` or `<event>` tag in `interface` is not closed.
    UnterminatedMessage { interface: String },
    /// A `<request>` or `<event>` in `interface` has no `name` attribute.
    MissingMessageName { interface: String },
    /// The file holds no `<interface>`.
    NoInterfaces,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedInterface => f.write_str("unterminated interface"),
            Self::MissingInterfaceName => f.write_str("interface has no name"),
            Self::MissingVersion { interface } => {
                write!(f, "interface {interface} has no version")
            }
            Self::InvalidVersion { interface, value } => {
                write!(f, "interface {interface} has invalid version {value:?}")
            }
            Self::UnterminatedMessage { interface } => {
                write!(f, "unterminated message in interface {interface}")
            }
            Self::MissingMessageName { interface } => {
                write!(f, "message in interface {interface} has no name")
            }
            Self::NoInterfaces => f.write_str("protocol contains no interfaces"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Reads every interface in `xml`, in file order.
///
/// # Errors
///
/// Returns a [`ParseError`] when a tag is unterminated, a required
/// attribute is missing or malformed, or the file has no interface.
pub fn parse(xml: &str) -> Result<Vec<Interface>, ParseError> {
    let xml = strip_comments(xml);
    let mut result = Vec::new();
    for chunk in xml.split("<interface ").skip(1) {
        let head_end = chunk.find('>').ok_or(ParseError::UnterminatedInterface)?;
        let head = &chunk[..head_end];
        let name = attr(head, "name")
            .ok_or(ParseError::MissingInterfaceName)?
            .to_owned();
        let Some(version) = attr(head, "version") else {
            return Err(ParseError::MissingVersion { interface: name });
        };
        let Ok(version) = version.parse() else {
            return Err(ParseError::InvalidVersion {
                value: version.to_owned(),
                interface: name,
            });
        };
        let body = chunk[head_end + 1..]
            .split("</interface>")
            .next()
            .ok_or(ParseError::UnterminatedInterface)?;
        let requests = messages(body, "request", &name)?;
        let events = messages(body, "event", &name)?;
        result.push(Interface {
            name,
            version,
            requests,
            events,
        });
    }
    if result.is_empty() {
        return Err(ParseError::NoInterfaces);
    }
    Ok(result)
}

/// `xml` without `<!-- ... -->` comments, so a commented-out element never
/// shifts the opcodes after it. An unterminated comment runs to the end.
fn strip_comments(xml: &str) -> Cow<'_, str> {
    if !xml.contains("<!--") {
        return Cow::Borrowed(xml);
    }
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some((before, after)) = rest.split_once("<!--") {
        out.push_str(before);
        rest = after.split_once("-->").map_or("", |(_, tail)| tail);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn messages(body: &str, tag: &str, interface: &str) -> Result<Vec<Message>, ParseError> {
    let marker = format!("<{tag} ");
    let closing = format!("</{tag}>");
    let unterminated = || ParseError::UnterminatedMessage {
        interface: interface.to_owned(),
    };
    let mut out = Vec::new();
    for chunk in body.split(&marker).skip(1) {
        let end = chunk.find('>').ok_or_else(unterminated)?;
        let head = &chunk[..end];
        let name = attr(head, "name")
            .ok_or_else(|| ParseError::MissingMessageName {
                interface: interface.to_owned(),
            })?
            .to_owned();
        let content = if head.trim_end().ends_with('/') {
            ""
        } else {
            chunk[end + 1..]
                .split(&closing)
                .next()
                .ok_or_else(unterminated)?
        };
        let fd_count = content
            .split("<arg ")
            .skip(1)
            .filter(|arg| attr(arg.split('>').next().unwrap_or(""), "type") == Some("fd"))
            .count();
        out.push(Message { name, fd_count });
    }
    Ok(out)
}

/// The value of attribute `key` in a tag's attribute text. Only a whole
/// attribute name matches: `name` does not match inside `type_name`.
fn attr<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    text.match_indices(&needle)
        .find(|&(at, _)| {
            text[..at]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
        })
        .and_then(|(at, _)| text[at + needle.len()..].split_once('"'))
        .map(|(value, _)| value)
}

/// Rust source with one module per interface: its `VERSION` and a
/// `REQ_<NAME>` opcode constant per request.
#[must_use]
pub fn generate_rust(interfaces: &[Interface]) -> String {
    let mut out = String::from("// @generated by crystal-protocol-gen\n");
    for interface in interfaces {
        // Writing to a `String` cannot fail.
        let _ = writeln!(
            out,
            "pub mod {} {{\n    pub const VERSION: u32 = {};",
            interface.name, interface.version
        );
        for (opcode, message) in interface.requests.iter().enumerate() {
            let _ = writeln!(
                out,
                "    pub const REQ_{}: u16 = {}; // {} fd(s)",
                message.name.to_ascii_uppercase(),
                opcode,
                message.fd_count
            );
        }
        out.push_str("}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_source_shape_is_stable() {
        let shm_xml = r#"<protocol name="x"><interface name="wl_shm" version="1"><request name="create_pool"><arg name="id" type="new_id"/><arg name="fd" type="fd"/></request><event name="format"><arg name="format" type="uint"/></event></interface></protocol>"#;
        let parsed = parse(shm_xml).unwrap();
        assert_eq!(
            parsed[0].requests[0],
            Message {
                name: "create_pool".into(),
                fd_count: 1
            }
        );
        assert!(generate_rust(&parsed).contains("REQ_CREATE_POOL"));

        let xml = r#"<interface name="a_v1" version="3"><request name="destroy" type="destructor"/><request name="send"><arg name="fd" type="fd"/></request></interface>"#;
        assert_eq!(
            generate_rust(&parse(xml).unwrap()),
            "// @generated by crystal-protocol-gen\n\
             pub mod a_v1 {\n    \
             pub const VERSION: u32 = 3;\n    \
             pub const REQ_DESTROY: u16 = 0; // 0 fd(s)\n    \
             pub const REQ_SEND: u16 = 1; // 1 fd(s)\n\
             }\n"
        );
    }

    #[test]
    fn comments_never_count_as_messages() {
        let xml = r#"<interface name="a" version="1"><!-- <request name="gone"/> --><request name="first"/><!-- <request name="also_gone"> --></interface>"#;
        let names: Vec<_> = parse(xml).unwrap()[0]
            .requests
            .iter()
            .map(|m| m.name.clone())
            .collect();
        assert_eq!(names, ["first"]);
        assert_eq!(attr(r#"type_name="x" name="y""#, "name"), Some("y"));
        assert_eq!(attr(r#"name="y""#, "name"), Some("y"));
        assert_eq!(attr(r#"type_name="x""#, "name"), None);
    }

    #[test]
    fn errors_name_the_interface_and_value() {
        let error = parse(r#"<interface name="a" version="x1"></interface>"#).unwrap_err();
        assert_eq!(
            error,
            ParseError::InvalidVersion {
                interface: "a".into(),
                value: "x1".into()
            }
        );
        assert_eq!(error.to_string(), r#"interface a has invalid version "x1""#);
        assert_eq!(parse("<protocol/>"), Err(ParseError::NoInterfaces));
        assert_eq!(
            parse(r#"<interface name="a" version="1"><event type="x"/></interface>"#),
            Err(ParseError::MissingMessageName {
                interface: "a".into()
            })
        );
    }

    #[test]
    fn every_protocol_file_parses() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        let mut files = 0;
        for entry in std::fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "xml") {
                let xml = std::fs::read_to_string(&path).unwrap();
                parse(&xml).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                files += 1;
            }
        }
        assert!(files >= 4);
    }

    #[test]
    fn a11y_protocol_pins_message_order_and_fds() {
        fn list(messages: &[Message]) -> Vec<(&str, usize)> {
            messages
                .iter()
                .map(|m| (m.name.as_str(), m.fd_count))
                .collect()
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        let xml = std::fs::read_to_string(root.join("crystal_a11y_v1.xml")).unwrap();
        let interfaces = parse(&xml).unwrap();
        let [provider, consumer, launcher, bridge] = &interfaces[..] else {
            panic!("expected four interfaces");
        };
        assert_eq!(provider.name, "crystal_a11y_provider_v1");
        assert_eq!(provider.version, 1);
        assert_eq!(
            list(&provider.requests),
            [
                ("destroy", 0),
                ("snapshot", 1),
                ("changed", 0),
                ("performed", 0),
                ("set_private", 0)
            ]
        );
        assert_eq!(
            list(&provider.events),
            [("subscribe", 0), ("snapshot_request", 0), ("perform", 0)]
        );
        assert_eq!(consumer.name, "crystal_a11y_consumer_v1");
        assert_eq!(consumer.version, 1);
        assert_eq!(
            list(&consumer.requests),
            [
                ("hello", 0),
                ("subscribe", 0),
                ("snapshot", 0),
                ("perform", 0),
                ("request_access", 0),
                ("activate_window", 0),
                ("launch", 0),
                ("highlight", 0),
                ("curtain", 0),
                ("capture_keys", 0),
                ("press_key", 0),
                ("type_text", 0),
                ("pointer", 0),
                ("scroll", 0),
                ("drag", 0),
                ("manage_window", 0),
                ("switch_workspace", 0),
            ]
        );
        assert_eq!(
            list(&consumer.events),
            [
                ("window", 0),
                ("window_removed", 0),
                ("focus", 0),
                ("snapshot", 1),
                ("changed", 0),
                ("result", 0),
                ("denied", 0),
                ("command", 0),
                ("transport", 2),
                ("access", 0),
                ("explore", 0),
                ("key", 0),
                ("keys_ended", 0),
            ]
        );
        assert_eq!(launcher.name, "crystal_agent_launcher_v1");
        assert_eq!(launcher.version, 1);
        assert_eq!(list(&launcher.requests), [("destroy", 0), ("start", 2)]);
        assert_eq!(list(&launcher.events), [("ended", 0)]);
        assert_eq!(bridge.name, "crystal_a11y_bridge_v1");
        assert_eq!(bridge.version, 1);
        assert_eq!(
            list(&bridge.requests),
            [
                ("destroy", 0),
                ("snapshot", 1),
                ("changed", 0),
                ("performed", 0),
                ("no_tree", 0)
            ]
        );
        assert_eq!(
            list(&bridge.events),
            [
                ("bus_socket", 1),
                ("enabled", 0),
                ("window", 0),
                ("window_removed", 0),
                ("subscribe", 0),
                ("snapshot_request", 0),
                ("perform", 0)
            ]
        );
    }
}
