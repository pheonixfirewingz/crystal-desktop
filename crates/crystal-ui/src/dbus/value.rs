//! D-Bus values: the type system, little-endian marshalling, and bounded
//! unmarshalling of message bodies from untrusted peers.
use std::io;

/// Deepest container nesting accepted (the specification allows 64).
const MAX_DEPTH: usize = 64;

/// Values one body may decode to. A `Value` costs tens of bytes against as
/// few as four on the wire (an `av` of bytes), so without a count a 4 MiB
/// message could become about 90 MB. `ay` counts once, however long.
const MAX_VALUES: usize = 64 * 1024;

/// One D-Bus value. Containers carry their element signatures so an empty
/// array still marshals with the right type.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Path(String),
    Signature(String),
    /// A Unix descriptor index (`h`). Crystal never receives descriptors
    /// over D-Bus, so the index is all that is kept.
    Fd(u32),
    Variant(Box<Value>),
    /// Compact representation of `ay` (avoids per-byte `Value` amplification).
    Bytes(Vec<u8>),
    Array {
        item: String,
        items: Vec<Value>,
    },
    Dict {
        key: String,
        value: String,
        entries: Vec<(Value, Value)>,
    },
    Struct(Vec<Value>),
}

impl Value {
    pub fn str(text: impl Into<String>) -> Self {
        Self::Str(text.into())
    }

    pub fn path(path: impl Into<String>) -> Self {
        Self::Path(path.into())
    }

    pub fn variant(value: Value) -> Self {
        Self::Variant(Box::new(value))
    }

    /// `ay`.
    pub fn bytes(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec())
    }

    /// `a{sv}` from name and value pairs; each value is wrapped in a variant.
    pub fn properties<'a>(entries: impl IntoIterator<Item = (&'a str, Value)>) -> Self {
        Self::Dict {
            key: "s".into(),
            value: "v".into(),
            entries: entries
                .into_iter()
                .map(|(name, value)| (Self::str(name), Self::variant(value)))
                .collect(),
        }
    }

    /// `a{sa{sv}}`, the shape of NetworkManager connection settings.
    pub fn settings<'a>(sections: impl IntoIterator<Item = (&'a str, Value)>) -> Self {
        Self::Dict {
            key: "s".into(),
            value: "a{sv}".into(),
            entries: sections
                .into_iter()
                .map(|(name, section)| (Self::str(name), section))
                .collect(),
        }
    }

    pub fn signature(&self) -> String {
        let mut signature = String::new();
        self.write_signature(&mut signature);
        signature
    }

    fn write_signature(&self, out: &mut String) {
        match self {
            Self::Byte(_) => out.push('y'),
            Self::Bool(_) => out.push('b'),
            Self::I16(_) => out.push('n'),
            Self::U16(_) => out.push('q'),
            Self::I32(_) => out.push('i'),
            Self::U32(_) => out.push('u'),
            Self::I64(_) => out.push('x'),
            Self::U64(_) => out.push('t'),
            Self::F64(_) => out.push('d'),
            Self::Str(_) => out.push('s'),
            Self::Path(_) => out.push('o'),
            Self::Signature(_) => out.push('g'),
            Self::Fd(_) => out.push('h'),
            Self::Variant(_) => out.push('v'),
            Self::Bytes(_) => out.push_str("ay"),
            Self::Array { item, .. } => {
                out.push('a');
                out.push_str(item);
            }
            Self::Dict { key, value, .. } => {
                out.push_str("a{");
                out.push_str(key);
                out.push_str(value);
                out.push('}');
            }
            Self::Struct(fields) => {
                out.push('(');
                fields.iter().for_each(|field| field.write_signature(out));
                out.push(')');
            }
        }
    }

    /// The value inside any number of variant wrappers.
    pub fn unvariant(&self) -> &Value {
        let mut value = self;
        while let Self::Variant(inner) = value {
            value = inner;
        }
        value
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.unvariant() {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_u8(&self) -> Option<u8> {
        match self.unvariant() {
            Self::Byte(value) => Some(*value),
            _ => None,
        }
    }

    /// Any unsigned or non-negative integer that fits in 32 bits.
    pub fn as_u32(&self) -> Option<u32> {
        match self.unvariant() {
            Self::Byte(value) => Some(u32::from(*value)),
            Self::U16(value) => Some(u32::from(*value)),
            Self::U32(value) | Self::Fd(value) => Some(*value),
            Self::I16(value) => u32::try_from(*value).ok(),
            Self::I32(value) => u32::try_from(*value).ok(),
            Self::U64(value) => u32::try_from(*value).ok(),
            Self::I64(value) => u32::try_from(*value).ok(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.unvariant() {
            Self::I16(value) => Some(i64::from(*value)),
            Self::I32(value) => Some(i64::from(*value)),
            Self::I64(value) => Some(*value),
            Self::U64(value) => i64::try_from(*value).ok(),
            other => other.as_u32().map(i64::from),
        }
    }

    /// Strings, object paths, and signatures.
    pub fn as_str(&self) -> Option<&str> {
        match self.unvariant() {
            Self::Str(text) | Self::Path(text) | Self::Signature(text) => Some(text),
            _ => None,
        }
    }

    /// The elements of an array (empty for anything else).
    pub fn items(&self) -> &[Value] {
        match self.unvariant() {
            Self::Array { items, .. } => items,
            _ => &[],
        }
    }

    /// An `ay` as owned bytes.
    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        match self.unvariant() {
            Self::Bytes(bytes) => Some(bytes.clone()),
            Self::Array { item, items } if item == "y" => items.iter().map(Value::as_u8).collect(),
            _ => None,
        }
    }

    /// An `ay` borrowed as a byte slice when stored compactly.
    pub fn as_byte_slice(&self) -> Option<&[u8]> {
        match self.unvariant() {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// The entries of a dictionary (empty for anything else).
    pub fn entries(&self) -> &[(Value, Value)] {
        match self.unvariant() {
            Self::Dict { entries, .. } => entries,
            _ => &[],
        }
    }

    /// The value under a string key of a dictionary, without its variant.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries()
            .iter()
            .find(|(name, _)| name.as_str() == Some(key))
            .map(|(_, value)| value.unvariant())
    }

    /// The fields of a struct (empty for anything else).
    pub fn fields(&self) -> &[Value] {
        match self.unvariant() {
            Self::Struct(fields) => fields,
            _ => &[],
        }
    }
}

/// A parsed complete type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Type {
    Basic(u8),
    Variant,
    Array(Box<Type>),
    Dict(Box<Type>, Box<Type>),
    Struct(Vec<Type>),
}

impl Type {
    fn alignment(&self) -> usize {
        match self {
            Self::Basic(b'y' | b'g') | Self::Variant => 1,
            Self::Basic(b'n' | b'q') => 2,
            Self::Basic(b'x' | b't' | b'd') | Self::Struct(_) => 8,
            Self::Dict(..) | Self::Array(_) | Self::Basic(_) => 4,
        }
    }

    fn signature(&self, out: &mut String) {
        match self {
            Self::Basic(code) => out.push(char::from(*code)),
            Self::Variant => out.push('v'),
            Self::Array(item) => {
                out.push('a');
                item.signature(out);
            }
            Self::Dict(key, value) => {
                out.push_str("a{");
                key.signature(out);
                value.signature(out);
                out.push('}');
            }
            Self::Struct(fields) => {
                out.push('(');
                fields.iter().for_each(|field| field.signature(out));
                out.push(')');
            }
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Parses a signature into its complete types.
pub(super) fn parse_signature(signature: &str) -> io::Result<Vec<Type>> {
    if signature.len() > 255 {
        return Err(invalid("D-Bus signature too long"));
    }
    let bytes = signature.as_bytes();
    let mut offset = 0;
    let mut types = Vec::new();
    while offset < bytes.len() {
        types.push(parse_type(bytes, &mut offset, 0)?);
    }
    Ok(types)
}

fn parse_type(bytes: &[u8], offset: &mut usize, depth: usize) -> io::Result<Type> {
    if depth > MAX_DEPTH {
        return Err(invalid("D-Bus signature nests too deeply"));
    }
    let code = *bytes
        .get(*offset)
        .ok_or_else(|| invalid("truncated D-Bus signature"))?;
    *offset += 1;
    Ok(match code {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'h' => Type::Basic(code),
        b'v' => Type::Variant,
        b'a' if bytes.get(*offset) == Some(&b'{') => {
            *offset += 1;
            let key = parse_type(bytes, offset, depth + 1)?;
            if !matches!(key, Type::Basic(_)) {
                return Err(invalid("D-Bus dictionary key is not basic"));
            }
            let value = parse_type(bytes, offset, depth + 1)?;
            if bytes.get(*offset) != Some(&b'}') {
                return Err(invalid("unterminated D-Bus dictionary entry"));
            }
            *offset += 1;
            Type::Dict(Box::new(key), Box::new(value))
        }
        b'a' => Type::Array(Box::new(parse_type(bytes, offset, depth + 1)?)),
        b'(' => {
            let mut fields = Vec::new();
            while bytes.get(*offset) != Some(&b')') {
                fields.push(parse_type(bytes, offset, depth + 1)?);
            }
            *offset += 1;
            if fields.is_empty() {
                return Err(invalid("empty D-Bus struct"));
            }
            Type::Struct(fields)
        }
        _ => return Err(invalid("unknown D-Bus type code")),
    })
}

pub(super) fn align(bytes: &mut Vec<u8>, alignment: usize) {
    let target = bytes.len().next_multiple_of(alignment);
    bytes.resize(target, 0);
}

/// Appends `value` to `out`, aligned relative to the start of `out` (the
/// message body, itself 8-aligned in the message).
pub fn encode(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Byte(v) => out.push(*v),
        Value::Bool(v) => put(out, 4, &u32::from(*v).to_le_bytes()),
        Value::I16(v) => put(out, 2, &v.to_le_bytes()),
        Value::U16(v) => put(out, 2, &v.to_le_bytes()),
        Value::I32(v) => put(out, 4, &v.to_le_bytes()),
        Value::U32(v) | Value::Fd(v) => put(out, 4, &v.to_le_bytes()),
        Value::I64(v) => put(out, 8, &v.to_le_bytes()),
        Value::U64(v) => put(out, 8, &v.to_le_bytes()),
        Value::F64(v) => put(out, 8, &v.to_le_bytes()),
        Value::Str(text) | Value::Path(text) => {
            put(out, 4, &(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
        Value::Signature(text) => put_signature(out, text),
        Value::Variant(inner) => {
            put_signature(out, &inner.signature());
            encode(inner, out);
        }
        Value::Bytes(bytes) => {
            let start = array_start(out, 1);
            out.extend_from_slice(bytes);
            finish_array(out, start);
        }
        Value::Array { item, items } => {
            let alignment = parse_signature(item)
                .ok()
                .and_then(|types| types.first().map(Type::alignment))
                .unwrap_or(1);
            let start = array_start(out, alignment);
            items.iter().for_each(|item| encode(item, out));
            finish_array(out, start);
        }
        Value::Dict { entries, .. } => {
            let start = array_start(out, 8);
            for (key, value) in entries {
                align(out, 8);
                encode(key, out);
                encode(value, out);
            }
            finish_array(out, start);
        }
        Value::Struct(fields) => {
            align(out, 8);
            fields.iter().for_each(|field| encode(field, out));
        }
    }
}

fn put(out: &mut Vec<u8>, alignment: usize, bytes: &[u8]) {
    align(out, alignment);
    out.extend_from_slice(bytes);
}

pub(super) fn put_signature(out: &mut Vec<u8>, signature: &str) {
    out.push(signature.len().min(255) as u8);
    out.extend_from_slice(&signature.as_bytes()[..signature.len().min(255)]);
    out.push(0);
}

/// Writes a length placeholder and the element padding; returns where the
/// length lives. The padding is not part of the array length.
fn array_start(out: &mut Vec<u8>, alignment: usize) -> (usize, usize) {
    align(out, 4);
    let length_at = out.len();
    out.extend_from_slice(&[0; 4]);
    align(out, alignment);
    (length_at, out.len())
}

fn finish_array(out: &mut [u8], (length_at, elements): (usize, usize)) {
    let length = (out.len() - elements) as u32;
    out[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
}

/// Marshals a list of arguments as a message body.
pub fn encode_body(args: &[Value]) -> (String, Vec<u8>) {
    let mut signature = String::new();
    let mut body = Vec::new();
    for arg in args {
        arg.write_signature(&mut signature);
        encode(arg, &mut body);
    }
    (signature, body)
}

/// Unmarshals a message body of `signature`.
pub fn decode_body(signature: &str, body: &[u8]) -> io::Result<Vec<Value>> {
    decode_at(signature, body, 0)
}

/// Unmarshals values of `signature` starting at `offset`, with alignment
/// counted from the start of `bytes`.
pub(super) fn decode_at(signature: &str, bytes: &[u8], offset: usize) -> io::Result<Vec<Value>> {
    let types = parse_signature(signature)?;
    let mut reader = Reader {
        bytes,
        offset,
        budget: MAX_VALUES,
    };
    let values = types
        .iter()
        .map(|ty| reader.value(ty, 0))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(values)
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
    /// Values still allowed (see [`MAX_VALUES`]).
    budget: usize,
}

impl Reader<'_> {
    fn align(&mut self, alignment: usize) -> io::Result<()> {
        let target = self.offset.next_multiple_of(alignment);
        if target > self.bytes.len() {
            return Err(invalid("truncated D-Bus value"));
        }
        self.offset = target;
        Ok(())
    }

    fn take(&mut self, alignment: usize, count: usize) -> io::Result<&[u8]> {
        self.align(alignment)?;
        let end = self
            .offset
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| invalid("truncated D-Bus value"))?;
        let bytes = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }

    fn take_array<const N: usize>(&mut self, alignment: usize) -> io::Result<[u8; N]> {
        self.take(alignment, N)?
            .first_chunk::<N>()
            .copied()
            .ok_or_else(|| invalid("truncated D-Bus value"))
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take_array::<4>(4)?))
    }

    fn text(&mut self, length: usize) -> io::Result<String> {
        let bytes = self.take(1, length + 1)?;
        if bytes[length] != 0 {
            return Err(invalid("unterminated D-Bus string"));
        }
        String::from_utf8(bytes[..length].to_vec()).map_err(|_| invalid("non-UTF-8 D-Bus string"))
    }

    fn signature(&mut self) -> io::Result<String> {
        let length = usize::from(self.take(1, 1)?[0]);
        self.text(length)
    }

    fn value(&mut self, ty: &Type, depth: usize) -> io::Result<Value> {
        if depth > MAX_DEPTH {
            return Err(invalid("D-Bus value nests too deeply"));
        }
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or_else(|| invalid("D-Bus body holds too many values"))?;
        Ok(match ty {
            Type::Basic(code) => match code {
                b'y' => Value::Byte(self.take(1, 1)?[0]),
                b'b' => Value::Bool(self.u32()? != 0),
                b'n' => Value::I16(i16::from_le_bytes(self.take_array::<2>(2)?)),
                b'q' => Value::U16(u16::from_le_bytes(self.take_array::<2>(2)?)),
                b'i' => Value::I32(self.u32()? as i32),
                b'u' => Value::U32(self.u32()?),
                b'h' => Value::Fd(self.u32()?),
                b'x' => Value::I64(i64::from_le_bytes(self.take_array::<8>(8)?)),
                b't' => Value::U64(u64::from_le_bytes(self.take_array::<8>(8)?)),
                b'd' => Value::F64(f64::from_le_bytes(self.take_array::<8>(8)?)),
                b's' | b'o' => {
                    let length = self.u32()? as usize;
                    let text = self.text(length)?;
                    if *code == b's' {
                        Value::Str(text)
                    } else {
                        Value::Path(text)
                    }
                }
                b'g' => Value::Signature(self.signature()?),
                _ => return Err(invalid("unknown D-Bus type code")),
            },
            Type::Variant => {
                let signature = self.signature()?;
                let types = parse_signature(&signature)?;
                let [inner] = types.as_slice() else {
                    return Err(invalid("D-Bus variant holds more than one type"));
                };
                Value::variant(self.value(inner, depth + 1)?)
            }
            Type::Array(item) if matches!(item.as_ref(), Type::Basic(b'y')) => {
                let end = self.array_end(1)?;
                let bytes = self.bytes[self.offset..end].to_vec();
                self.offset = end;
                Value::Bytes(bytes)
            }
            Type::Array(item) => {
                let end = self.array_end(item.alignment())?;
                let mut items = Vec::new();
                while self.offset < end {
                    items.push(self.value(item, depth + 1)?);
                }
                if self.offset != end {
                    return Err(invalid("D-Bus array length mismatch"));
                }
                let mut signature = String::new();
                item.signature(&mut signature);
                Value::Array {
                    item: signature,
                    items,
                }
            }
            Type::Dict(key, value) => {
                let end = self.array_end(8)?;
                let mut entries = Vec::new();
                while self.offset < end {
                    self.align(8)?;
                    let k = self.value(key, depth + 1)?;
                    let v = self.value(value, depth + 1)?;
                    entries.push((k, v));
                }
                if self.offset != end {
                    return Err(invalid("D-Bus dictionary length mismatch"));
                }
                let (mut key_signature, mut value_signature) = (String::new(), String::new());
                key.signature(&mut key_signature);
                value.signature(&mut value_signature);
                Value::Dict {
                    key: key_signature,
                    value: value_signature,
                    entries,
                }
            }
            Type::Struct(fields) => {
                self.align(8)?;
                Value::Struct(
                    fields
                        .iter()
                        .map(|field| self.value(field, depth + 1))
                        .collect::<io::Result<_>>()?,
                )
            }
        })
    }

    fn array_end(&mut self, alignment: usize) -> io::Result<usize> {
        let length = self.u32()? as usize;
        if length > 64 * 1024 * 1024 {
            return Err(invalid("D-Bus array too long"));
        }
        self.align(alignment)?;
        let end = self
            .offset
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| invalid("truncated D-Bus array"))?;
        Ok(end)
    }

    /// Steps over one value of `ty` without decoding it (arrays jump by
    /// their length), so a large byte array costs nothing.
    fn skip(&mut self, ty: &Type, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(invalid("D-Bus value nests too deeply"));
        }
        match ty {
            Type::Basic(b'y') => drop(self.take(1, 1)?),
            Type::Basic(b'n' | b'q') => drop(self.take(2, 2)?),
            Type::Basic(b'x' | b't' | b'd') => drop(self.take(8, 8)?),
            Type::Basic(b's' | b'o') => {
                let length = self.u32()? as usize;
                self.take(1, length + 1)?;
            }
            Type::Basic(b'g') => {
                let length = usize::from(self.take(1, 1)?[0]);
                self.take(1, length + 1)?;
            }
            Type::Basic(_) => drop(self.take(4, 4)?),
            Type::Variant => {
                let signature = self.signature()?;
                let types = parse_signature(&signature)?;
                let [inner] = types.as_slice() else {
                    return Err(invalid("D-Bus variant holds more than one type"));
                };
                self.skip(inner, depth + 1)?;
            }
            Type::Array(item) => self.offset = self.array_end(item.alignment())?,
            Type::Dict(..) => self.offset = self.array_end(8)?,
            Type::Struct(fields) => {
                self.align(8)?;
                for field in fields {
                    self.skip(field, depth + 1)?;
                }
            }
        }
        Ok(())
    }
}

/// The offset just past one value of the single complete type `signature`
/// at `offset`, found without decoding it.
pub(super) fn skip_at(signature: &str, bytes: &[u8], offset: usize) -> io::Result<usize> {
    let types = parse_signature(signature)?;
    let [ty] = types.as_slice() else {
        return Err(invalid("expected one complete D-Bus type"));
    };
    let mut reader = Reader {
        bytes,
        offset,
        budget: MAX_VALUES,
    };
    reader.skip(ty, 0)?;
    Ok(reader.offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_values_round_trip() {
        let args = vec![
            Value::str("org.bluez.Adapter1"),
            Value::properties([
                ("Powered", Value::Bool(true)),
                ("Ssid", Value::bytes(b"crystal-home")),
                ("Strength", Value::Byte(72)),
                ("LastScan", Value::I64(-3)),
            ]),
            Value::Array {
                item: "o".into(),
                items: vec![],
            },
            Value::Struct(vec![Value::Byte(1), Value::U64(7), Value::path("/a")]),
            Value::settings([(
                "802-11-wireless-security",
                Value::properties([("psk", Value::str("secret"))]),
            )]),
        ];
        let (signature, body) = encode_body(&args);
        assert_eq!(signature, "sa{sv}ao(yto)a{sa{sv}}");
        let decoded = decode_body(&signature, &body).unwrap();
        assert_eq!(decoded, args);
        assert_eq!(
            decoded[1].get("Powered").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            decoded[1].get("Ssid").and_then(Value::as_bytes).as_deref(),
            Some(&b"crystal-home"[..])
        );
        assert_eq!(decoded[1].get("Strength").and_then(Value::as_u32), Some(72));
        assert_eq!(
            decoded[4]
                .get("802-11-wireless-security")
                .and_then(|section| section.get("psk"))
                .and_then(Value::as_str),
            Some("secret")
        );
    }

    #[test]
    fn array_padding_is_outside_the_length() {
        // An empty array of 8-aligned structs after a byte: the length is 0
        // even though padding follows it.
        let (signature, body) = encode_body(&[
            Value::Byte(1),
            Value::Array {
                item: "(tt)".into(),
                items: vec![],
            },
        ]);
        assert_eq!(&body[4..8], &0u32.to_le_bytes());
        assert_eq!(body.len(), 8);
        assert_eq!(decode_body(&signature, &body).unwrap().len(), 2);
        let (signature, body) = encode_body(&[Value::Array {
            item: "t".into(),
            items: vec![Value::U64(5)],
        }]);
        assert_eq!(&body[0..4], &8u32.to_le_bytes());
        assert_eq!(decode_body(&signature, &body).unwrap()[0].items().len(), 1);
    }

    #[test]
    fn rejects_hostile_bodies() {
        assert!(decode_body("s", &[200, 0, 0, 0, b'a']).is_err());
        assert!(decode_body("ay", &[0xff, 0xff, 0xff, 0x7f]).is_err());
        assert!(decode_body("v", &[1, b'a', 0]).is_err());
        assert!(parse_signature("a{vs}").is_err());
        assert!(parse_signature("(").is_err());
        assert!(parse_signature(&"a".repeat(100)).is_err());
        // A variant cannot smuggle unbounded recursion.
        let mut body = Vec::new();
        for _ in 0..80 {
            put_signature(&mut body, "v");
        }
        assert!(decode_body("v", &body).is_err());
        // An `av` of bytes stops at the value budget, while `ay` of the
        // same length is one value.
        let count = MAX_VALUES + 1;
        let mut items = Vec::new();
        for _ in 0..count {
            put_signature(&mut items, "y");
            items.push(7);
        }
        let mut av = (items.len() as u32).to_le_bytes().to_vec();
        av.extend(&items);
        assert!(decode_body("av", &av).is_err());
        let mut ay = (items.len() as u32).to_le_bytes().to_vec();
        ay.extend(&items);
        assert!(decode_body("ay", &ay).is_ok());
    }
}
