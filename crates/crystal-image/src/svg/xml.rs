//! The part of XML that SVG files need: elements with their attributes and
//! text, namespaces, entities (those a file declares too), and CDATA.
//! Nothing outside the file is ever read.

use std::borrow::Cow;
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Elements read at most, and how deep they may nest.
const MAX_NODES: usize = 500_000;
const MAX_DEPTH: usize = 512;
/// Characters all entities together may expand to.
const MAX_EXPANSION: usize = 1 << 22;

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const XLINK_NAMESPACE: &str = "http://www.w3.org/1999/xlink";

/// An element, or a stretch of text (whose name is empty).
#[derive(Debug, Default)]
pub(super) struct Node {
    /// The local name; empty for text.
    pub name: String,
    /// Whether this is an SVG element rather than an editor's own.
    pub is_svg: bool,
    /// Local names (`href` for `xlink:href`) and values.
    pub attributes: Vec<(String, String)>,
    pub text: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

impl Node {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A document's nodes; the first is the root element.
#[derive(Debug, Default)]
pub(super) struct Document {
    pub nodes: Vec<Node>,
}

impl Document {
    /// The text inside `node`, joined.
    pub fn text_of(&self, node: usize) -> String {
        let children = self.nodes[node].children.iter();
        children
            .map(|&child| self.nodes[child].text.as_str())
            .collect()
    }
}

/// The file as text, whatever encoding it declares of the common ones.
pub(super) fn text(data: &[u8]) -> Cow<'_, str> {
    let wide = |pairs: &[u8], from: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = pairs.as_chunks::<2>().0.iter().map(|&b| from(b)).collect();
        Cow::Owned(String::from_utf16_lossy(&units))
    };
    match data {
        [0xff, 0xfe, rest @ ..] => return wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => return wide(rest, u16::from_be_bytes),
        _ => {}
    }
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    match std::str::from_utf8(data) {
        Ok(text) => Cow::Borrowed(text),
        // Latin-1 is what files that are not UTF-8 nearly always are.
        Err(_) => Cow::Owned(data.iter().map(|&byte| char::from(byte)).collect()),
    }
}

struct Parser<'a> {
    rest: &'a str,
    entities: Vec<(&'a str, &'a str)>,
    expanded: usize,
    /// Namespace prefixes in scope, with the depth they belong to.
    prefixes: Vec<(usize, &'a str, String)>,
}

/// Reads `source` into a [`Document`].
pub(super) fn parse(source: &str) -> io::Result<Document> {
    let mut parser = Parser {
        rest: source,
        entities: Vec::new(),
        expanded: 0,
        prefixes: Vec::new(),
    };
    let mut document = Document::default();
    // Open elements, and their names as written.
    let mut open: Vec<(usize, &str)> = Vec::new();
    // What follows the entities being read.
    let mut after_entity: Vec<&str> = Vec::new();
    loop {
        if parser.rest.is_empty() {
            let Some(rest) = after_entity.pop() else {
                break;
            };
            parser.rest = rest;
            continue;
        }
        let start = parser.rest.find('<').unwrap_or(parser.rest.len());
        if let Some((at, value, rest)) = parser.elements_in(&parser.rest[..start])? {
            let text = parser.expand(&parser.rest[..at], 0)?;
            if let Some(&(parent, _)) = open.last() {
                add_text(&mut document, parent, text)?;
            }
            if after_entity.len() >= 8 {
                return Err(invalid("The drawing's entities are too large."));
            }
            after_entity.push(&parser.rest[rest..]);
            parser.rest = value;
            continue;
        }
        let (text, rest) = parser.rest.split_at(start);
        parser.rest = rest;
        if let Some(&(parent, _)) = open.last()
            && !text.is_empty()
        {
            let text = parser.expand(text, 0)?;
            add_text(&mut document, parent, text)?;
        }
        if rest.is_empty() {
            continue;
        }
        if let Some(rest) = rest.strip_prefix("<!--") {
            parser.rest = after(rest, "-->");
        } else if let Some(rest) = rest.strip_prefix("<![CDATA[") {
            let end = rest.find("]]>").unwrap_or(rest.len());
            if let Some(&(parent, _)) = open.last() {
                add_text(&mut document, parent, rest[..end].to_owned())?;
            }
            parser.rest = after(rest, "]]>");
        } else if rest.starts_with("<?") {
            parser.rest = after(rest, "?>");
        } else if rest.starts_with("<!") {
            parser.declaration();
        } else if let Some(rest) = rest.strip_prefix("</") {
            let end = rest.find('>').unwrap_or(rest.len());
            let name = rest[..end].trim();
            parser.rest = after(rest, ">");
            // A stray end tag is skipped, a missing one implied.
            if let Some(at) = open.iter().rposition(|&(_, known)| known == name) {
                open.truncate(at);
                parser.prefixes.retain(|&(depth, _, _)| depth < at);
            }
            if open.is_empty() {
                break;
            }
        } else {
            let depth = open.len();
            let parent = open.last().map(|&(node, _)| node);
            let (name, closed, node) = parser.element(depth, parent)?;
            if document.nodes.len() >= MAX_NODES || depth >= MAX_DEPTH {
                return Err(invalid("The drawing has too many elements."));
            }
            let index = document.nodes.len();
            document.nodes.push(node);
            if let Some(parent) = parent {
                document.nodes[parent].children.push(index);
            }
            if closed {
                parser.prefixes.retain(|&(known, _, _)| known < depth);
                if open.is_empty() {
                    break;
                }
            } else {
                open.push((index, name));
            }
        }
    }
    if document.nodes.is_empty() {
        return Err(invalid("The drawing has no elements."));
    }
    Ok(document)
}

fn add_text(document: &mut Document, parent: usize, text: String) -> io::Result<()> {
    if document.nodes.len() >= MAX_NODES {
        return Err(invalid("The drawing has too many elements."));
    }
    let index = document.nodes.len();
    document.nodes.push(Node {
        text,
        parent: Some(parent),
        ..Node::default()
    });
    document.nodes[parent].children.push(index);
    Ok(())
}

/// What follows the first `end` in `text`.
fn after<'a>(text: &'a str, end: &str) -> &'a str {
    text.find(end).map_or("", |at| &text[at + end.len()..])
}

fn is_name_end(c: char) -> bool {
    c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/' | '<')
}

impl<'a> Parser<'a> {
    /// `<!DOCTYPE …>`, whose inner subset may declare entities.
    fn declaration(&mut self) {
        let end = self.rest.find('>').unwrap_or(self.rest.len());
        let subset = self.rest.find('[').filter(|&at| at < end);
        let Some(start) = subset else {
            self.rest = after(self.rest, ">");
            return;
        };
        let mut rest = &self.rest[start + 1..];
        loop {
            rest = rest.trim_start();
            if let Some(after_comment) = rest.strip_prefix("<!--") {
                rest = after(after_comment, "-->");
            } else if let Some(entity) = rest.strip_prefix("<!ENTITY") {
                let entity = entity.trim_start();
                let name_end = entity.find(is_name_end).unwrap_or(entity.len());
                let (name, value) = entity.split_at(name_end);
                let value = value.trim_start();
                rest = value;
                if let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) {
                    let value = &value[1..];
                    let end = value.find(quote).unwrap_or(value.len());
                    self.entities.push((name, &value[..end]));
                    rest = &value[end..];
                }
                rest = after(rest, ">");
            } else if rest.starts_with('<') {
                rest = after(rest, ">");
            } else {
                self.rest = after(rest, ">");
                return;
            }
        }
    }

    /// The first entity in `text` that holds elements: where it is, its
    /// value, and where the text goes on.
    fn elements_in(&mut self, text: &str) -> io::Result<Option<(usize, &'a str, usize)>> {
        if self.entities.is_empty() {
            return Ok(None);
        }
        for (at, _) in text.match_indices('&') {
            let name = &text[at + 1..];
            let Some(end) = name.find(';') else {
                break;
            };
            let known = self
                .entities
                .iter()
                .find(|(known, _)| *known == &name[..end]);
            if let Some(&(_, value)) = known
                && value.contains('<')
            {
                self.expanded += value.len();
                if self.expanded > MAX_EXPANSION {
                    return Err(invalid("The drawing's entities are too large."));
                }
                return Ok(Some((at, value, at + end + 2)));
            }
        }
        Ok(None)
    }

    /// Replaces the entities in `text`.
    fn expand(&mut self, text: &str, depth: usize) -> io::Result<String> {
        if !text.contains('&') {
            return Ok(text.to_owned());
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find('&') {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            let Some(end) = rest.find(';').filter(|&end| end <= 64) else {
                out.push('&');
                continue;
            };
            let name = &rest[..end];
            let character = match name {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => name.strip_prefix('#').and_then(|number| {
                    let hex = number.strip_prefix(['x', 'X']);
                    let code = match hex {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => number.parse(),
                    };
                    char::from_u32(code.ok()?)
                }),
            };
            if let Some(character) = character {
                out.push(character);
            } else if let Some(&(_, value)) = self.entities.iter().find(|(known, _)| *known == name)
            {
                self.expanded += value.len();
                // Entities that hold each other grow without end.
                if depth > 8 || self.expanded > MAX_EXPANSION {
                    return Err(invalid("The drawing's entities are too large."));
                }
                let value = self.expand(value, depth + 1)?;
                out.push_str(&value);
            } else {
                out.push('&');
                continue;
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Reads a start tag; returns its name as written, whether it also ends
    /// the element, and the element.
    fn element(
        &mut self,
        depth: usize,
        parent: Option<usize>,
    ) -> io::Result<(&'a str, bool, Node)> {
        let rest = &self.rest[1..];
        let end = rest.find(is_name_end).unwrap_or(rest.len());
        let (name, mut rest) = rest.split_at(end);
        if name.is_empty() {
            return Err(invalid("The drawing is not valid XML."));
        }
        let mut written: Vec<(&'a str, String)> = Vec::new();
        let closed = loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix("/>") {
                rest = after;
                break true;
            }
            if let Some(after) = rest.strip_prefix('>') {
                rest = after;
                break false;
            }
            if rest.is_empty() {
                return Err(invalid("The drawing ends early."));
            }
            let end = rest.find(is_name_end).unwrap_or(rest.len());
            if end == 0 {
                // Not a name: skip the character.
                rest = &rest[rest.chars().next().map_or(1, char::len_utf8)..];
                continue;
            }
            let (attribute, after) = rest.split_at(end);
            rest = after.trim_start();
            let Some(value) = rest.strip_prefix('=') else {
                continue;
            };
            let value = value.trim_start();
            let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                rest = value;
                continue;
            };
            let value = &value[1..];
            let Some(end) = value.find(quote) else {
                return Err(invalid("The drawing ends early."));
            };
            rest = &value[end + 1..];
            let value = self.expand(&value[..end], 0)?;
            match attribute.strip_prefix("xmlns") {
                Some("") => self.prefixes.push((depth, "", value)),
                Some(prefix) if prefix.starts_with(':') => {
                    self.prefixes.push((depth, &prefix[1..], value));
                }
                _ => written.push((attribute, value)),
            }
        };
        self.rest = rest;
        let namespace = |prefix: &str| {
            let mut known = self.prefixes.iter().rev();
            known
                .find(|(_, known, _)| *known == prefix)
                .map(|(_, _, uri)| uri.as_str())
        };
        let (prefix, local) = name.split_once(':').unwrap_or(("", name));
        // Files without any namespace are drawings all the same.
        let is_svg = namespace(prefix).map_or(prefix.is_empty() || prefix == "svg", |uri| {
            uri == SVG_NAMESPACE
        });
        let mut attributes: Vec<(String, String)> = Vec::with_capacity(written.len());
        for (attribute, value) in written {
            let name = match attribute.split_once(':') {
                None => attribute,
                Some(("xml", "space")) => "xml:space",
                Some(("xml", _)) => continue,
                Some((prefix, "href"))
                    if namespace(prefix)
                        .map_or(prefix == "xlink", |uri| uri == XLINK_NAMESPACE) =>
                {
                    // The plain attribute wins, wherever it stands.
                    if attributes.iter().any(|(name, _)| name == "href") {
                        continue;
                    }
                    "href"
                }
                Some(_) => continue,
            };
            match attributes.iter_mut().find(|(known, _)| known == name) {
                Some(known) => known.1 = value,
                None => attributes.push((name.to_owned(), value)),
            }
        }
        let node = Node {
            name: local.to_owned(),
            is_svg,
            attributes,
            text: String::new(),
            parent,
            children: Vec::new(),
        };
        Ok((name, closed, node))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_elements_entities_and_namespaces() {
        let document = parse(
            r##"<?xml version="1.0"?><!-- <x> --><!DOCTYPE svg [ <!ENTITY red "#f00"> ]>
            <s:svg xmlns:s="http://www.w3.org/2000/svg" xmlns:l="http://www.w3.org/1999/xlink"
             xmlns:e="editor"><s:rect fill='&red;' l:href="#a" e:x="1"/><e:thing/>
             <s:text>a &lt;&#x62;<![CDATA[<c>]]></s:text></s:svg>"##,
        )
        .unwrap();
        let nodes = &document.nodes;
        assert!(nodes[0].is_svg && nodes[0].name == "svg");
        assert_eq!(nodes[1].attribute("fill"), Some("#f00"));
        assert_eq!(nodes[1].attribute("href"), Some("#a"));
        assert_eq!(nodes[1].attribute("x"), None);
        let named = |name: &str| nodes.iter().position(|node| node.name == name).unwrap();
        assert!(!nodes[named("thing")].is_svg);
        assert_eq!(document.text_of(named("text")), "a <b<c>");
    }

    #[test]
    fn damaged_and_hostile_files_end() {
        for bad in [
            "",
            "<",
            "<svg",
            "<svg a='",
            "<!DOCTYPE [",
            "<svg/",
            "&a;",
            "<!--",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let mut bomb = String::from("<!DOCTYPE svg [<!ENTITY a0 'xxxxxxxxxxxxxxxx'>");
        for at in 1..20 {
            bomb.push_str(&format!(
                "<!ENTITY a{at} '{}'>",
                format!("&a{};", at - 1).repeat(16)
            ));
        }
        bomb.push_str("]><svg>&a19;</svg>");
        assert!(parse(&bomb).is_err());
        assert!(parse(&"<g>".repeat(10_000)).is_err());
    }
}
