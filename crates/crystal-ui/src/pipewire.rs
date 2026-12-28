//! Pure-Rust native PipeWire wire-protocol client (`$XDG_RUNTIME_DIR/pipewire-0`).
//!
//! Speaks PipeWire's 16-byte framed binary protocol and SPA POD encoding directly
//! over a Unix-domain socket with zero C libraries or `unsafe` code. Supports
//! mixer enumeration (sinks, sources, defaults, app streams, cards/profiles),
//! volume/mute/balance/default/profile control, and pollable event subscriptions.

use crate::pulse::{AudioDevice, Card, Change, Mixer, SinkState, Stream};
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::net::UnixStream;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

const CORE_ID: u32 = 0;
const CLIENT_ID: u32 = 1;
const REGISTRY_ID: u32 = 2;

const CORE_METHOD_HELLO: u8 = 1;
const CORE_METHOD_SYNC: u8 = 2;
const CORE_METHOD_PONG: u8 = 3;
const CORE_METHOD_GET_REGISTRY: u8 = 5;

const CORE_EVENT_DONE: u8 = 1;
const CORE_EVENT_PING: u8 = 2;
const CORE_EVENT_ERROR: u8 = 3;

const CLIENT_METHOD_UPDATE_PROPERTIES: u8 = 2;

const REGISTRY_METHOD_BIND: u8 = 1;
const REGISTRY_EVENT_GLOBAL: u8 = 0;
const REGISTRY_EVENT_GLOBAL_REMOVE: u8 = 1;

const NODE_METHOD_SUBSCRIBE_PARAMS: u8 = 1;
const NODE_METHOD_ENUM_PARAMS: u8 = 2;
const NODE_METHOD_SET_PARAM: u8 = 3;
const NODE_EVENT_INFO: u8 = 0;
const NODE_EVENT_PARAM: u8 = 1;

const DEVICE_METHOD_SUBSCRIBE_PARAMS: u8 = 1;
const DEVICE_METHOD_ENUM_PARAMS: u8 = 2;
const DEVICE_METHOD_SET_PARAM: u8 = 3;
const DEVICE_EVENT_PARAM: u8 = 1;

const METADATA_METHOD_SET_PROPERTY: u8 = 1;
const METADATA_EVENT_PROPERTY: u8 = 0;

const PW_VERSION_CORE: i32 = 3;
const PW_VERSION_REGISTRY: i32 = 3;
const PW_VERSION_NODE: u32 = 3;
const PW_VERSION_DEVICE: u32 = 3;
const PW_VERSION_METADATA: u32 = 3;

const SPA_TYPE_NONE: u32 = 1;
const SPA_TYPE_BOOL: u32 = 2;
const SPA_TYPE_ID: u32 = 3;
const SPA_TYPE_INT: u32 = 4;
const SPA_TYPE_FLOAT: u32 = 6;
const SPA_TYPE_STRING: u32 = 8;
const SPA_TYPE_ARRAY: u32 = 13;
const SPA_TYPE_STRUCT: u32 = 14;
const SPA_TYPE_OBJECT: u32 = 15;

const SPA_TYPE_OBJECT_PROPS: u32 = 0x40002;
const SPA_TYPE_OBJECT_PARAM_PROFILE: u32 = 0x40007;
const SPA_TYPE_OBJECT_PARAM_ROUTE: u32 = 0x40009;

const SPA_PARAM_PROPS: u32 = 2;
const SPA_PARAM_ENUM_PROFILE: u32 = 8;
const SPA_PARAM_PROFILE: u32 = 9;
const SPA_PARAM_ROUTE: u32 = 13;

const SPA_PROP_VOLUME: u32 = 0x10003;
const SPA_PROP_MUTE: u32 = 0x10004;
const SPA_PROP_CHANNEL_VOLUMES: u32 = 0x10008;
const SPA_PROP_CHANNEL_MAP: u32 = 0x1000b;
const SPA_PROP_SOFT_MUTE: u32 = 0x1000f;
const SPA_PROP_SOFT_VOLUMES: u32 = 0x10010;

const SPA_PARAM_ROUTE_INDEX: u32 = 1;
const SPA_PARAM_ROUTE_DEVICE: u32 = 3;
const SPA_PARAM_ROUTE_PROPS: u32 = 10;
const SPA_PARAM_ROUTE_SAVE: u32 = 13;

const SPA_PARAM_PROFILE_INDEX: u32 = 1;
const SPA_PARAM_PROFILE_NAME: u32 = 2;
const SPA_PARAM_PROFILE_DESCRIPTION: u32 = 3;
const SPA_PARAM_PROFILE_AVAILABLE: u32 = 5;

const NORMAL_VOLUME: f32 = 65_536.0;
const MAX_VOLUME: u32 = 65_536 * 3 / 2;
const CLIENT_NAME: &str = "Crystal Shell";
const MAX_MSG_SIZE: usize = 512 * 1024;
const MAX_GLOBALS: usize = 512;

/// Returns the PipeWire native socket path (`$PIPEWIRE_RUNTIME_DIR/pipewire-0`
/// or `$XDG_RUNTIME_DIR/pipewire-0`).
pub fn socket_path() -> Option<PathBuf> {
    if let Some(name) = std::env::var_os("PIPEWIRE_REMOTE") {
        let p = PathBuf::from(&name);
        if p.is_absolute() {
            return Some(p);
        }
        let dir = std::env::var_os("PIPEWIRE_RUNTIME_DIR")
            .map(PathBuf::from)
            .or_else(crystal_sys::dirs::runtime_dir)?;
        return Some(dir.join(name));
    }
    let dir = std::env::var_os("PIPEWIRE_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(crystal_sys::dirs::runtime_dir)?;
    Some(dir.join("pipewire-0"))
}

pub fn is_available() -> bool {
    socket_path().is_some_and(|path| path.exists())
}

// ---------------------------------------------------------------------------
// SPA POD encoder / decoder
// ---------------------------------------------------------------------------

fn pad8(len: usize) -> usize {
    (len + 7) & !7
}

struct PodWriter {
    buf: Vec<u8>,
}

impl PodWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(128),
        }
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }

    fn pad(&mut self) {
        let target = pad8(self.buf.len());
        self.buf.resize(target, 0);
    }

    fn push_header(&mut self, size: u32, kind: u32) {
        self.buf.extend_from_slice(&size.to_ne_bytes());
        self.buf.extend_from_slice(&kind.to_ne_bytes());
    }

    fn none(&mut self) {
        self.push_header(0, SPA_TYPE_NONE);
    }

    fn bool(&mut self, value: bool) {
        self.push_header(4, SPA_TYPE_BOOL);
        self.buf.extend_from_slice(&u32::from(value).to_ne_bytes());
        self.pad();
    }

    fn id(&mut self, value: u32) {
        self.push_header(4, SPA_TYPE_ID);
        self.buf.extend_from_slice(&value.to_ne_bytes());
        self.pad();
    }

    fn int(&mut self, value: i32) {
        self.push_header(4, SPA_TYPE_INT);
        self.buf.extend_from_slice(&value.to_ne_bytes());
        self.pad();
    }

    fn string(&mut self, value: &str) {
        let len = value.len() + 1;
        self.push_header(len as u32, SPA_TYPE_STRING);
        self.buf.extend_from_slice(value.as_bytes());
        self.buf.push(0);
        self.pad();
    }

    fn array_f32(&mut self, values: &[f32]) {
        let body_len = 8 + values.len() * 4;
        self.push_header(body_len as u32, SPA_TYPE_ARRAY);
        self.buf.extend_from_slice(&4u32.to_ne_bytes());
        self.buf.extend_from_slice(&SPA_TYPE_FLOAT.to_ne_bytes());
        for &v in values {
            self.buf.extend_from_slice(&v.to_ne_bytes());
        }
        self.pad();
    }

    fn array_id(&mut self, values: &[u32]) {
        let body_len = 8 + values.len() * 4;
        self.push_header(body_len as u32, SPA_TYPE_ARRAY);
        self.buf.extend_from_slice(&4u32.to_ne_bytes());
        self.buf.extend_from_slice(&SPA_TYPE_ID.to_ne_bytes());
        for &v in values {
            self.buf.extend_from_slice(&v.to_ne_bytes());
        }
        self.pad();
    }

    fn struct_pod(&mut self, f: impl FnOnce(&mut Self)) {
        let start = self.buf.len();
        self.push_header(0, SPA_TYPE_STRUCT);
        let body_start = self.buf.len();
        f(self);
        let body_len = (self.buf.len() - body_start) as u32;
        self.buf[start..start + 4].copy_from_slice(&body_len.to_ne_bytes());
        self.pad();
    }

    fn object_pod(&mut self, object_type: u32, object_id: u32, f: impl FnOnce(&mut Self)) {
        let start = self.buf.len();
        self.push_header(0, SPA_TYPE_OBJECT);
        let body_start = self.buf.len();
        self.buf.extend_from_slice(&object_type.to_ne_bytes());
        self.buf.extend_from_slice(&object_id.to_ne_bytes());
        f(self);
        let body_len = (self.buf.len() - body_start) as u32;
        self.buf[start..start + 4].copy_from_slice(&body_len.to_ne_bytes());
        self.pad();
    }

    fn prop(&mut self, key: u32, value: impl FnOnce(&mut Self)) {
        self.buf.extend_from_slice(&key.to_ne_bytes());
        self.buf.extend_from_slice(&0u32.to_ne_bytes()); // flags
        value(self);
    }
}

#[derive(Clone, Copy)]
struct Pod<'a> {
    kind: u32,
    body: &'a [u8],
}

fn read_pod(data: &[u8]) -> Option<(Pod<'_>, &[u8])> {
    if data.len() < 8 {
        return None;
    }
    let size = u32::from_ne_bytes(data[0..4].try_into().ok()?) as usize;
    let kind = u32::from_ne_bytes(data[4..8].try_into().ok()?);
    let end = 8usize.checked_add(size)?;
    if end > data.len() {
        return None;
    }
    let next = pad8(end).min(data.len());
    Some((
        Pod {
            kind,
            body: &data[8..end],
        },
        &data[next..],
    ))
}

impl<'a> Pod<'a> {
    fn as_bool(self) -> Option<bool> {
        (self.kind == SPA_TYPE_BOOL)
            .then(|| {
                self.body
                    .first_chunk::<4>()
                    .map(|b| u32::from_ne_bytes(*b) != 0)
            })
            .flatten()
    }

    fn as_id(self) -> Option<u32> {
        (self.kind == SPA_TYPE_ID)
            .then(|| self.body.first_chunk::<4>().map(|b| u32::from_ne_bytes(*b)))
            .flatten()
    }

    fn as_int(self) -> Option<i32> {
        (self.kind == SPA_TYPE_INT)
            .then(|| self.body.first_chunk::<4>().map(|b| i32::from_ne_bytes(*b)))
            .flatten()
    }

    fn as_float(self) -> Option<f32> {
        (self.kind == SPA_TYPE_FLOAT)
            .then(|| self.body.first_chunk::<4>().map(|b| f32::from_ne_bytes(*b)))
            .flatten()
    }

    fn as_str(self) -> Option<&'a str> {
        if self.kind != SPA_TYPE_STRING {
            return None;
        }
        let end = self
            .body
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.body.len());
        std::str::from_utf8(&self.body[..end]).ok()
    }

    fn as_f32_array(self) -> Option<Vec<f32>> {
        if self.kind != SPA_TYPE_ARRAY || self.body.len() < 8 {
            return None;
        }
        let child_size = u32::from_ne_bytes(self.body[0..4].try_into().ok()?) as usize;
        let child_type = u32::from_ne_bytes(self.body[4..8].try_into().ok()?);
        if child_type != SPA_TYPE_FLOAT || child_size != 4 {
            return None;
        }
        Some(
            self.body[8..]
                .as_chunks::<4>()
                .0
                .iter()
                .take(32)
                .map(|c| f32::from_ne_bytes(*c))
                .collect(),
        )
    }

    fn as_id_array(self) -> Option<Vec<u32>> {
        if self.kind != SPA_TYPE_ARRAY || self.body.len() < 8 {
            return None;
        }
        let child_size = u32::from_ne_bytes(self.body[0..4].try_into().ok()?) as usize;
        let child_type = u32::from_ne_bytes(self.body[4..8].try_into().ok()?);
        if child_type != SPA_TYPE_ID || child_size != 4 {
            return None;
        }
        Some(
            self.body[8..]
                .as_chunks::<4>()
                .0
                .iter()
                .take(32)
                .map(|c| u32::from_ne_bytes(*c))
                .collect(),
        )
    }

    fn struct_fields(self) -> Vec<Pod<'a>> {
        if self.kind != SPA_TYPE_STRUCT {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut rest = self.body;
        while let Some((pod, next)) = read_pod(rest) {
            out.push(pod);
            rest = next;
        }
        out
    }

    fn object_props(self) -> Option<ObjectPod<'a>> {
        if self.kind != SPA_TYPE_OBJECT || self.body.len() < 8 {
            return None;
        }
        let obj_type = u32::from_ne_bytes(self.body[0..4].try_into().ok()?);
        let mut props = Vec::new();
        let mut rest = &self.body[8..];
        while rest.len() >= 16 {
            let key = u32::from_ne_bytes(rest[0..4].try_into().ok()?);
            let _flags = u32::from_ne_bytes(rest[4..8].try_into().ok()?);
            let Some((val, next)) = read_pod(&rest[8..]) else {
                break;
            };
            props.push((key, val));
            rest = next;
        }
        Some(ObjectPod { obj_type, props })
    }
}

struct ObjectPod<'a> {
    obj_type: u32,
    props: Vec<(u32, Pod<'a>)>,
}

fn linear_to_pa_volume(linear: f32) -> u32 {
    if !linear.is_finite() || linear <= 0.0 {
        return 0;
    }
    ((linear.cbrt() * NORMAL_VOLUME).round() as u32).min(MAX_VOLUME)
}

fn pa_volume_to_linear(vol: u32) -> f32 {
    let x = (vol.min(MAX_VOLUME) as f32) / NORMAL_VOLUME;
    x * x * x
}

fn spa_channel_to_pa(ch: u32) -> u8 {
    match ch {
        2 => 0,  // MONO
        3 => 1,  // FL
        4 => 2,  // FR
        5 => 3,  // FC
        12 => 5, // RL
        13 => 6, // RR
        6 => 7,  // LFE
        7 => 10, // SL
        8 => 11, // SR
        _ => 0,
    }
}

/// The `name` field of a PipeWire metadata value (`{"name":"..."}`).
fn extract_json_name(json: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(json)
        .ok()?
        .get("name")?
    {
        serde_json::Value::String(name) => Some(name.clone()),
        _ => None,
    }
}

fn format_json_name(name: &str) -> String {
    serde_json::json!({ "name": name }).to_string()
}

// ---------------------------------------------------------------------------
// Wire connection
// ---------------------------------------------------------------------------

struct PwMessage {
    id: u32,
    opcode: u8,
    body: Vec<u8>,
}

struct PwConn {
    stream: UnixStream,
    seq: u32,
    next_proxy: u32,
    /// Received bytes not yet forming a whole message.
    inbuf: Vec<u8>,
    /// Bytes of `inbuf` already handed out as messages. Consumed bytes are
    /// dropped in one move when the buffer runs dry or passes half, so a
    /// burst drains in linear time.
    inpos: usize,
}

impl PwConn {
    fn connect() -> io::Result<Self> {
        let path = socket_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no PipeWire runtime directory")
        })?;
        let stream = UnixStream::connect(&path)?;
        let timeout = Some(Duration::from_secs(2));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let mut conn = Self {
            stream,
            seq: 0,
            next_proxy: 3, // 0=Core, 1=Client, 2=Registry
            inbuf: Vec::new(),
            inpos: 0,
        };
        conn.hello()?;
        Ok(conn)
    }

    fn alloc_proxy(&mut self) -> u32 {
        let id = self.next_proxy;
        self.next_proxy = self.next_proxy.saturating_add(1);
        id
    }

    fn send(&mut self, id: u32, opcode: u8, pod: &[u8]) -> io::Result<u32> {
        if pod.len() > 0x00ff_ffff {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PipeWire message too large",
            ));
        }
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let word1 = ((opcode as u32) << 24) | (pod.len() as u32);
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(&id.to_ne_bytes());
        hdr[4..8].copy_from_slice(&word1.to_ne_bytes());
        hdr[8..12].copy_from_slice(&seq.to_ne_bytes());
        // hdr[12..16] = n_fds = 0
        self.stream.write_all(&hdr)?;
        self.stream.write_all(pod)?;
        Ok(seq)
    }

    /// Reads one whole message. Bytes of a message that arrives split across
    /// reads stay buffered, so a nonblocking `WouldBlock` mid-message never
    /// loses framing: the next call resumes where this one stopped.
    fn read_msg(&mut self) -> io::Result<PwMessage> {
        loop {
            let pending = &self.inbuf[self.inpos..];
            if let Some(header) = pending.first_chunk::<16>() {
                let word1 = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
                let size = (word1 & 0x00ff_ffff) as usize;
                if size > MAX_MSG_SIZE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "PipeWire message exceeds bound",
                    ));
                }
                if pending.len() >= 16 + size {
                    let id = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
                    let body = pending[16..16 + size].to_vec();
                    self.inpos += 16 + size;
                    if self.inpos == self.inbuf.len() {
                        // Keep no idle buffer capacity after a large burst.
                        self.inbuf = Vec::new();
                        self.inpos = 0;
                    }
                    return Ok(PwMessage {
                        id,
                        opcode: (word1 >> 24) as u8,
                        body,
                    });
                }
            }
            if self.inpos > 0 && self.inpos * 2 >= self.inbuf.len() {
                self.inbuf.drain(..self.inpos);
                self.inpos = 0;
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "PipeWire closed the connection",
                    ));
                }
                Ok(n) => self.inbuf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn hello(&mut self) -> io::Result<()> {
        let mut w = PodWriter::new();
        w.struct_pod(|w| w.int(PW_VERSION_CORE));
        self.send(CORE_ID, CORE_METHOD_HELLO, &w.finish())?;

        let mut w = PodWriter::new();
        w.struct_pod(|w| {
            w.struct_pod(|w| {
                w.int(1);
                w.string("application.name");
                w.string(CLIENT_NAME);
            });
        });
        self.send(CLIENT_ID, CLIENT_METHOD_UPDATE_PROPERTIES, &w.finish())?;

        let mut w = PodWriter::new();
        w.struct_pod(|w| {
            w.int(PW_VERSION_REGISTRY);
            w.int(REGISTRY_ID as i32);
        });
        self.send(CORE_ID, CORE_METHOD_GET_REGISTRY, &w.finish())?;
        Ok(())
    }

    fn send_sync(&mut self, tag: i32) -> io::Result<()> {
        let mut w = PodWriter::new();
        w.struct_pod(|w| {
            w.int(0);
            w.int(tag);
        });
        self.send(CORE_ID, CORE_METHOD_SYNC, &w.finish())?;
        Ok(())
    }

    /// Answers a core `ping` with its `pong`; true when `msg` was one.
    fn answer_ping(&mut self, msg: &PwMessage) -> bool {
        if msg.id != CORE_ID || msg.opcode != CORE_EVENT_PING {
            return false;
        }
        if let Some((pod, _)) = read_pod(&msg.body) {
            let fields = pod.struct_fields();
            if let (Some(pid), Some(pseq)) = (
                fields.first().and_then(|p| p.as_int()),
                fields.get(1).and_then(|p| p.as_int()),
            ) {
                let _ = self.send_pong(pid, pseq);
            }
        }
        true
    }

    fn send_pong(&mut self, id: i32, seq: i32) -> io::Result<()> {
        let mut w = PodWriter::new();
        w.struct_pod(|w| {
            w.int(id);
            w.int(seq);
        });
        self.send(CORE_ID, CORE_METHOD_PONG, &w.finish())?;
        Ok(())
    }

    fn bind_global(&mut self, global_id: u32, iface: &str, version: u32) -> io::Result<u32> {
        let proxy = self.alloc_proxy();
        let mut w = PodWriter::new();
        w.struct_pod(|w| {
            w.int(global_id as i32);
            w.string(iface);
            w.int(version as i32);
            w.int(proxy as i32);
        });
        self.send(REGISTRY_ID, REGISTRY_METHOD_BIND, &w.finish())?;
        Ok(proxy)
    }

    fn enum_params(&mut self, proxy: u32, opcode: u8, param_id: u32) -> io::Result<()> {
        let mut w = PodWriter::new();
        w.struct_pod(|w| {
            w.int(0); // seq
            w.id(param_id);
            w.int(0); // start
            w.int(i32::MAX); // num
            w.none(); // filter
        });
        self.send(proxy, opcode, &w.finish())?;
        Ok(())
    }

    fn subscribe_params(&mut self, proxy: u32, opcode: u8, ids: &[u32]) -> io::Result<()> {
        let mut w = PodWriter::new();
        w.struct_pod(|w| w.array_id(ids));
        self.send(proxy, opcode, &w.finish())?;
        Ok(())
    }

    fn sync_until(&mut self, tag: i32, mut on_msg: impl FnMut(&PwMessage)) -> io::Result<()> {
        self.send_sync(tag)?;
        loop {
            let msg = self.read_msg()?;
            if msg.id == CORE_ID {
                if msg.opcode == CORE_EVENT_DONE {
                    if let Some((pod, _)) = read_pod(&msg.body) {
                        let fields = pod.struct_fields();
                        if fields.get(1).and_then(|p| p.as_int()) == Some(tag) {
                            return Ok(());
                        }
                    }
                } else if self.answer_ping(&msg) {
                } else if msg.opcode == CORE_EVENT_ERROR {
                    continue;
                }
            }
            on_msg(&msg);
        }
    }
}

// ---------------------------------------------------------------------------
// Registry state & queries
// ---------------------------------------------------------------------------

struct GlobalEntry {
    id: u32,
    iface: String,
    props: HashMap<String, String>,
}

fn parse_global(body: &[u8]) -> Option<GlobalEntry> {
    let (pod, _) = read_pod(body)?;
    let fields = pod.struct_fields();
    let id = fields.first()?.as_int()? as u32;
    let iface = fields.get(2)?.as_str()?.to_owned();
    let mut props = HashMap::new();
    if let Some(dict) = fields.get(4) {
        let df = dict.struct_fields();
        let mut i = 1;
        while i + 1 < df.len() {
            if let (Some(k), Some(v)) = (df[i].as_str(), df[i + 1].as_str()) {
                props.insert(k.to_owned(), v.to_owned());
            }
            i += 2;
        }
    }
    Some(GlobalEntry { id, iface, props })
}

#[derive(Default)]
struct NodeProps {
    volumes: Vec<u32>,
    positions: Vec<u8>,
    muted: bool,
}

fn apply_props_param(param: Pod<'_>, state: &mut NodeProps) {
    let Some(obj) = param.object_props() else {
        return;
    };
    if obj.obj_type != SPA_TYPE_OBJECT_PROPS {
        return;
    }
    let mut channel_vols: Option<Vec<u32>> = None;
    let mut soft_vols: Option<Vec<u32>> = None;
    let mut scalar_vol: Option<u32> = None;
    for (key, val) in obj.props {
        match key {
            SPA_PROP_MUTE | SPA_PROP_SOFT_MUTE => {
                if let Some(m) = val.as_bool() {
                    state.muted = m;
                }
            }
            SPA_PROP_CHANNEL_VOLUMES => {
                if let Some(arr) = val.as_f32_array()
                    && !arr.is_empty()
                {
                    channel_vols = Some(arr.into_iter().map(linear_to_pa_volume).collect());
                }
            }
            SPA_PROP_SOFT_VOLUMES => {
                if let Some(arr) = val.as_f32_array()
                    && !arr.is_empty()
                {
                    soft_vols = Some(arr.into_iter().map(linear_to_pa_volume).collect());
                }
            }
            SPA_PROP_VOLUME => {
                if let Some(v) = val.as_float() {
                    scalar_vol = Some(linear_to_pa_volume(v));
                }
            }
            SPA_PROP_CHANNEL_MAP => {
                if let Some(arr) = val.as_id_array() {
                    state.positions = arr.into_iter().map(spa_channel_to_pa).collect();
                }
            }
            _ => {}
        }
    }
    if let Some(vols) = channel_vols.or(soft_vols) {
        state.volumes = vols;
    } else if let Some(v) = scalar_vol
        && state.volumes.is_empty()
    {
        state.volumes = vec![v, v];
    }
}

fn collect_globals(conn: &mut PwConn) -> io::Result<Vec<GlobalEntry>> {
    let mut globals = Vec::new();
    conn.sync_until(1, |msg| {
        if msg.id == REGISTRY_ID
            && msg.opcode == REGISTRY_EVENT_GLOBAL
            && globals.len() < MAX_GLOBALS
            && let Some(entry) = parse_global(&msg.body)
        {
            globals.push(entry);
        }
    })?;
    Ok(globals)
}

/// Waits, up to `timeout`, for a node named `name` to appear and returns its
/// global id. Blocks on the registry's events; nothing is polled.
pub fn wait_for_node(name: &str, timeout: Duration) -> io::Result<u32> {
    let mut conn = PwConn::connect()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no PipeWire node {name}"),
            ));
        }
        conn.stream.set_read_timeout(Some(remaining))?;
        let msg = match conn.read_msg() {
            Ok(msg) => msg,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if conn.answer_ping(&msg) {
            continue;
        }
        if msg.id == REGISTRY_ID
            && msg.opcode == REGISTRY_EVENT_GLOBAL
            && let Some(global) = parse_global(&msg.body)
            && global.iface == "PipeWire:Interface:Node"
            && global.props.get("node.name").map(String::as_str) == Some(name)
        {
            return Ok(global.id);
        }
    }
}

/// How much audio state [`read_mixer`] and [`PwSubscription::connect`] track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixerDetail {
    /// Sinks, sources, and default metadata (what the shell shows).
    Summary,
    /// Also application streams, recordings, and sound cards (what Settings shows).
    Full,
}

impl MixerDetail {
    const fn is_full(self) -> bool {
        matches!(self, Self::Full)
    }
}

pub fn read_mixer(detail: MixerDetail) -> io::Result<Mixer> {
    let detailed = detail.is_full();
    let mut conn = PwConn::connect()?;
    let globals = collect_globals(&mut conn)?;

    let mut default_meta_proxy = None;
    let mut node_proxies: HashMap<u32, usize> = HashMap::new();
    let mut node_props: HashMap<u32, NodeProps> = HashMap::new();

    for (idx, g) in globals.iter().enumerate() {
        match g.iface.as_str() {
            "PipeWire:Interface:Metadata"
                if g.props.get("metadata.name").map(String::as_str) == Some("default") =>
            {
                default_meta_proxy = Some(conn.bind_global(
                    g.id,
                    "PipeWire:Interface:Metadata",
                    PW_VERSION_METADATA,
                )?);
            }
            "PipeWire:Interface:Node" => {
                let class = g.props.get("media.class").map(String::as_str).unwrap_or("");
                let interesting = matches!(
                    class,
                    "Audio/Sink" | "Audio/Source" | "Audio/Source/Virtual"
                ) || (detailed
                    && matches!(class, "Stream/Output/Audio" | "Stream/Input/Audio"));
                if interesting {
                    let proxy =
                        conn.bind_global(g.id, "PipeWire:Interface:Node", PW_VERSION_NODE)?;
                    conn.enum_params(proxy, NODE_METHOD_ENUM_PARAMS, SPA_PARAM_PROPS)?;
                    node_proxies.insert(proxy, idx);
                    node_props.insert(proxy, NodeProps::default());
                }
            }
            _ => {}
        }
    }

    let mut default_sink = String::new();
    let mut configured_sink = String::new();
    let mut default_source = String::new();
    let mut configured_source = String::new();

    conn.sync_until(2, |msg| {
        if Some(msg.id) == default_meta_proxy && msg.opcode == METADATA_EVENT_PROPERTY {
            if let Some((pod, _)) = read_pod(&msg.body) {
                let fields = pod.struct_fields();
                let key = fields.get(1).and_then(|p| p.as_str()).unwrap_or("");
                let val = fields.get(3).and_then(|p| p.as_str()).unwrap_or("");
                if let Some(name) = extract_json_name(val) {
                    match key {
                        "default.audio.sink" => default_sink = name,
                        "default.configured.audio.sink" => configured_sink = name,
                        "default.audio.source" => default_source = name,
                        "default.configured.audio.source" => configured_source = name,
                        _ => {}
                    }
                }
            }
        } else if msg.opcode == NODE_EVENT_PARAM
            && let Some(state) = node_props.get_mut(&msg.id)
            && let Some((pod, _)) = read_pod(&msg.body)
        {
            let fields = pod.struct_fields();
            if let Some(param) = fields.get(4) {
                apply_props_param(*param, state);
            }
        }
    })?;

    let mut mixer = Mixer {
        default_sink: if !default_sink.is_empty() {
            default_sink
        } else {
            configured_sink
        },
        default_source: if !default_source.is_empty() {
            default_source
        } else {
            configured_source
        },
        ..Mixer::default()
    };

    for (proxy, idx) in node_proxies {
        let g = &globals[idx];
        let class = g.props.get("media.class").map(String::as_str).unwrap_or("");
        let props = node_props.remove(&proxy).unwrap_or_default();
        let volumes = if props.volumes.is_empty() {
            vec![NORMAL_VOLUME as u32, NORMAL_VOLUME as u32]
        } else {
            props.volumes
        };
        let positions = if props.positions.len() == volumes.len() {
            props.positions
        } else if volumes.len() == 2 {
            vec![1, 2]
        } else {
            vec![0; volumes.len()]
        };

        let device = || {
            let name = g.props.get("node.name").cloned().unwrap_or_default();
            let description = g
                .props
                .get("node.description")
                .or_else(|| g.props.get("node.nick"))
                .cloned()
                .unwrap_or_else(|| name.clone());
            AudioDevice {
                index: g.id,
                name,
                description,
                volumes: volumes.clone(),
                positions: positions.clone(),
                muted: props.muted,
            }
        };
        match class {
            "Audio/Sink" => mixer.sinks.push(device()),
            "Audio/Source" | "Audio/Source/Virtual" => mixer.sources.push(device()),
            "Stream/Output/Audio" if detailed => {
                let app = g
                    .props
                    .get("application.name")
                    .or_else(|| g.props.get("node.name"))
                    .cloned()
                    .unwrap_or_default();
                if app != CLIENT_NAME && !app.is_empty() {
                    mixer.streams.push(Stream {
                        index: g.id,
                        app,
                        volumes,
                        muted: props.muted,
                    });
                }
            }
            "Stream/Input/Audio" if detailed => {
                let app = g
                    .props
                    .get("application.name")
                    .or_else(|| g.props.get("node.name"))
                    .cloned()
                    .unwrap_or_default();
                if app != CLIENT_NAME && !app.is_empty() && !mixer.recorders.contains(&app) {
                    mixer.recorders.push(app);
                }
            }
            _ => {}
        }
    }

    mixer.sinks.sort_by_key(|d| d.index);
    mixer.sources.sort_by_key(|d| d.index);
    mixer.streams.sort_by_key(|s| s.index);

    if mixer.default_sink.is_empty()
        && let Some(first) = mixer.sinks.first()
    {
        mixer.default_sink = first.name.clone();
    }
    if mixer.default_source.is_empty()
        && let Some(first) = mixer.sources.first()
    {
        mixer.default_source = first.name.clone();
    }

    Ok(mixer)
}

pub fn read_default_sink() -> io::Result<SinkState> {
    let mixer = read_mixer(MixerDetail::Summary)?;
    let sink = mixer
        .sink()
        .or_else(|| mixer.sinks.first())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no PipeWire audio sink"))?;
    Ok(SinkState {
        index: sink.index,
        name: sink.name.clone(),
        volumes: sink.volumes.clone(),
        muted: sink.muted,
    })
}

/// A volume or mute change for one sink, source, or stream.
#[derive(Clone, Debug, PartialEq)]
enum VolumeChange {
    /// Linear (cubic-mapped) channel volumes.
    Volumes(Vec<f32>),
    Mute(bool),
}

impl VolumeChange {
    /// Writes the change as `Props` object properties.
    fn write_props(&self, w: &mut PodWriter) {
        match self {
            Self::Volumes(linear) => w.prop(SPA_PROP_CHANNEL_VOLUMES, |w| w.array_f32(linear)),
            Self::Mute(muted) => w.prop(SPA_PROP_MUTE, |w| w.bool(*muted)),
        }
    }
}

/// `pw_node.set_param(Props)`: the node's own volume. Used for streams and
/// for nodes with no device route.
fn encode_node_props(change: &VolumeChange) -> Vec<u8> {
    let mut w = PodWriter::new();
    w.struct_pod(|w| {
        w.id(SPA_PARAM_PROPS);
        w.int(0);
        w.object_pod(SPA_TYPE_OBJECT_PROPS, SPA_PARAM_PROPS, |w| {
            change.write_props(w);
        });
    });
    w.finish()
}

/// `pw_device.set_param(Route)` with the change in the route's props and
/// `save` set, as pipewire-pulse and wpctl do: the session manager stores
/// a route's volume per port, so it survives restarts and replugging.
fn encode_route_props(route_index: i32, route_device: i32, change: &VolumeChange) -> Vec<u8> {
    let mut w = PodWriter::new();
    w.struct_pod(|w| {
        w.id(SPA_PARAM_ROUTE);
        w.int(0);
        w.object_pod(SPA_TYPE_OBJECT_PARAM_ROUTE, SPA_PARAM_ROUTE, |w| {
            w.prop(SPA_PARAM_ROUTE_INDEX, |w| w.int(route_index));
            w.prop(SPA_PARAM_ROUTE_DEVICE, |w| w.int(route_device));
            w.prop(SPA_PARAM_ROUTE_PROPS, |w| {
                w.object_pod(SPA_TYPE_OBJECT_PROPS, SPA_PARAM_ROUTE, |w| {
                    change.write_props(w);
                });
            });
            w.prop(SPA_PARAM_ROUTE_SAVE, |w| w.bool(true));
        });
    });
    w.finish()
}

/// The `(index, device)` of an active `Route` param.
fn parse_route(param: Pod<'_>) -> Option<(i32, i32)> {
    let obj = param.object_props()?;
    if obj.obj_type != SPA_TYPE_OBJECT_PARAM_ROUTE {
        return None;
    }
    let mut index = None;
    let mut device = None;
    for (key, value) in obj.props {
        match key {
            SPA_PARAM_ROUTE_INDEX => index = value.as_int(),
            SPA_PARAM_ROUTE_DEVICE => device = value.as_int(),
            _ => {}
        }
    }
    Some((index?, device?))
}

/// The properties dictionary of a `pw_node.info` event.
fn parse_node_info_props(body: &[u8]) -> Option<HashMap<String, String>> {
    let (pod, _) = read_pod(body)?;
    let dict = pod.struct_fields().get(8)?.struct_fields();
    let mut props = HashMap::new();
    for pair in dict.get(1..)?.chunks_exact(2) {
        if let (Some(key), Some(value)) = (pair[0].as_str(), pair[1].as_str()) {
            props.insert(key.to_owned(), value.to_owned());
        }
    }
    Some(props)
}

/// The node's device and its card-profile device number, from the node's
/// `device.id` and `card.profile.device` properties (in the node's info;
/// the registry does not carry the second). Sinks and sources of a sound
/// card have them; streams and virtual nodes do not.
fn node_device_route(props: &HashMap<String, String>) -> Option<(u32, i32)> {
    let device = props.get("device.id")?.parse().ok()?;
    let route_device = props.get("card.profile.device")?.parse().ok()?;
    Some((device, route_device))
}

/// Applies `change` to node `node_id`: through its device's active route
/// when it has one, otherwise through the node's own `Props`.
fn set_node_volume_change(node_id: u32, change: &VolumeChange) -> io::Result<()> {
    let mut conn = PwConn::connect()?;
    let node = conn.bind_global(node_id, "PipeWire:Interface:Node", PW_VERSION_NODE)?;
    let mut route = None;
    conn.sync_until(1, |msg| {
        if msg.id == node
            && msg.opcode == NODE_EVENT_INFO
            && let Some(props) = parse_node_info_props(&msg.body)
        {
            route = node_device_route(&props);
        }
    })?;
    if let Some((device_id, route_device)) = route {
        let proxy = conn.bind_global(device_id, "PipeWire:Interface:Device", PW_VERSION_DEVICE)?;
        conn.enum_params(proxy, DEVICE_METHOD_ENUM_PARAMS, SPA_PARAM_ROUTE)?;
        let mut route_index = None;
        conn.sync_until(2, |msg| {
            if msg.id == proxy
                && msg.opcode == DEVICE_EVENT_PARAM
                && let Some((pod, _)) = read_pod(&msg.body)
                && let Some(param) = pod.struct_fields().get(4)
                && let Some((index, device)) = parse_route(*param)
                && device == route_device
            {
                route_index = Some(index);
            }
        })?;
        if let Some(index) = route_index {
            let body = encode_route_props(index, route_device, change);
            conn.send(proxy, DEVICE_METHOD_SET_PARAM, &body)?;
            return conn.sync_until(3, |_| {});
        }
    }
    conn.send(node, NODE_METHOD_SET_PARAM, &encode_node_props(change))?;
    conn.sync_until(3, |_| {})
}

pub fn set_node_volumes(node_id: u32, volumes: &[u32]) -> io::Result<()> {
    let linear = volumes.iter().map(|&v| pa_volume_to_linear(v)).collect();
    set_node_volume_change(node_id, &VolumeChange::Volumes(linear))
}

pub fn set_node_muted(node_id: u32, muted: bool) -> io::Result<()> {
    set_node_volume_change(node_id, &VolumeChange::Mute(muted))
}

pub fn set_default(key: &str, name: &str) -> io::Result<()> {
    let mut conn = PwConn::connect()?;
    let globals = collect_globals(&mut conn)?;
    let meta = globals
        .iter()
        .find(|g| {
            g.iface == "PipeWire:Interface:Metadata"
                && g.props.get("metadata.name").map(String::as_str) == Some("default")
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no PipeWire default metadata"))?;
    let proxy = conn.bind_global(meta.id, "PipeWire:Interface:Metadata", PW_VERSION_METADATA)?;
    let json = format_json_name(name);
    let mut w = PodWriter::new();
    w.struct_pod(|w| {
        w.int(0); // subject
        w.string(key);
        w.string("Spa:String:JSON");
        w.string(&json);
    });
    conn.send(proxy, METADATA_METHOD_SET_PROPERTY, &w.finish())?;
    conn.sync_until(2, |_| {})
}

pub fn read_cards() -> io::Result<Vec<Card>> {
    let mut conn = PwConn::connect()?;
    let globals = collect_globals(&mut conn)?;
    let mut dev_proxies: HashMap<u32, usize> = HashMap::new();
    let mut profiles_by_proxy: HashMap<u32, Vec<(i32, String, String)>> = HashMap::new();
    let mut active_by_proxy: HashMap<u32, String> = HashMap::new();

    for (idx, g) in globals.iter().enumerate() {
        if g.iface == "PipeWire:Interface:Device"
            && g.props.get("media.class").map(String::as_str) == Some("Audio/Device")
        {
            let proxy = conn.bind_global(g.id, "PipeWire:Interface:Device", PW_VERSION_DEVICE)?;
            conn.enum_params(proxy, DEVICE_METHOD_ENUM_PARAMS, SPA_PARAM_ENUM_PROFILE)?;
            conn.enum_params(proxy, DEVICE_METHOD_ENUM_PARAMS, SPA_PARAM_PROFILE)?;
            dev_proxies.insert(proxy, idx);
        }
    }

    conn.sync_until(2, |msg| {
        if msg.opcode != DEVICE_EVENT_PARAM || !dev_proxies.contains_key(&msg.id) {
            return;
        }
        let Some((pod, _)) = read_pod(&msg.body) else {
            return;
        };
        let fields = pod.struct_fields();
        let Some(param_id) = fields.get(1).and_then(|p| p.as_id()) else {
            return;
        };
        let Some(param) = fields.get(4) else {
            return;
        };
        let Some(obj) = param.object_props() else {
            return;
        };
        if obj.obj_type != SPA_TYPE_OBJECT_PARAM_PROFILE {
            return;
        }
        let mut idx_val = None;
        let mut name = None;
        let mut desc = None;
        let mut available = 2u32; // SPA_PARAM_AVAILABILITY_yes
        for (k, v) in obj.props {
            match k {
                SPA_PARAM_PROFILE_INDEX => idx_val = v.as_int(),
                SPA_PARAM_PROFILE_NAME => name = v.as_str().map(str::to_owned),
                SPA_PARAM_PROFILE_DESCRIPTION => desc = v.as_str().map(str::to_owned),
                SPA_PARAM_PROFILE_AVAILABLE => {
                    if let Some(a) = v.as_id() {
                        available = a;
                    }
                }
                _ => {}
            }
        }
        if let Some(name) = name {
            if param_id == SPA_PARAM_PROFILE {
                active_by_proxy.insert(msg.id, name);
            } else if param_id == SPA_PARAM_ENUM_PROFILE && available != 1 {
                let d = desc.unwrap_or_else(|| name.clone());
                profiles_by_proxy
                    .entry(msg.id)
                    .or_default()
                    .push((idx_val.unwrap_or(0), name, d));
            }
        }
    })?;

    let mut cards = Vec::new();
    for (proxy, gidx) in dev_proxies {
        let g = &globals[gidx];
        let list = profiles_by_proxy.remove(&proxy).unwrap_or_default();
        if list.len() <= 1 {
            continue;
        }
        let name = g.props.get("device.name").cloned().unwrap_or_default();
        let description = g
            .props
            .get("device.description")
            .or_else(|| g.props.get("device.nick"))
            .cloned()
            .unwrap_or_else(|| name.clone());
        let active = active_by_proxy.remove(&proxy).unwrap_or_default();
        cards.push(Card {
            index: g.id,
            name,
            description,
            profiles: list.into_iter().map(|(_, n, d)| (n, d)).collect(),
            active,
        });
    }
    cards.sort_by_key(|c| c.index);
    Ok(cards)
}

pub fn set_card_profile(card_id: u32, profile_name: &str) -> io::Result<()> {
    let mut conn = PwConn::connect()?;
    let proxy = conn.bind_global(card_id, "PipeWire:Interface:Device", PW_VERSION_DEVICE)?;
    conn.enum_params(proxy, DEVICE_METHOD_ENUM_PARAMS, SPA_PARAM_ENUM_PROFILE)?;
    let mut found_index: Option<i32> = None;
    conn.sync_until(1, |msg| {
        if msg.id != proxy || msg.opcode != DEVICE_EVENT_PARAM {
            return;
        }
        let Some((pod, _)) = read_pod(&msg.body) else {
            return;
        };
        let fields = pod.struct_fields();
        let Some(param) = fields.get(4) else {
            return;
        };
        let Some(obj) = param.object_props() else {
            return;
        };
        if obj.obj_type != SPA_TYPE_OBJECT_PARAM_PROFILE {
            return;
        }
        let mut idx_val = None;
        let mut name = None;
        for (k, v) in obj.props {
            if k == SPA_PARAM_PROFILE_INDEX {
                idx_val = v.as_int();
            } else if k == SPA_PARAM_PROFILE_NAME {
                name = v.as_str();
            }
        }
        if name == Some(profile_name) {
            found_index = idx_val;
        }
    })?;
    let profile_index = found_index
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "PipeWire profile not found"))?;
    let mut w = PodWriter::new();
    w.struct_pod(|w| {
        w.id(SPA_PARAM_PROFILE);
        w.int(0);
        w.object_pod(SPA_TYPE_OBJECT_PARAM_PROFILE, SPA_PARAM_PROFILE, |w| {
            w.prop(SPA_PARAM_PROFILE_INDEX, |w| w.int(profile_index));
        });
    });
    conn.send(proxy, DEVICE_METHOD_SET_PARAM, &w.finish())?;
    conn.sync_until(2, |_| {})
}

// ---------------------------------------------------------------------------
// Pollable PipeWire subscription
// ---------------------------------------------------------------------------

pub struct PwSubscription {
    conn: PwConn,
    detail: MixerDetail,
    device_proxies: std::collections::HashSet<u32>,
    node_proxies: std::collections::HashSet<u32>,
    metadata_proxy: Option<u32>,
    /// Maps watched global id to bound proxy id so removals clean up stale proxies.
    global_to_proxy: HashMap<u32, u32>,
    /// Global ids of the audio objects whose removal is a mixer change.
    watched: std::collections::HashSet<u32>,
}

fn merge_change(current: Option<Change>, next: Option<Change>) -> Option<Change> {
    match (current, next) {
        (Some(Change::Card), _) | (_, Some(Change::Card)) => Some(Change::Card),
        (Some(Change::Mixer), _) | (_, Some(Change::Mixer)) => Some(Change::Mixer),
        (None, None) => None,
    }
}

/// Whether a registry global is an audio object the mixer shows.
fn watches(g: &GlobalEntry, detail: MixerDetail) -> bool {
    let detailed = detail.is_full();
    let class = g.props.get("media.class").map(String::as_str).unwrap_or("");
    match g.iface.as_str() {
        "PipeWire:Interface:Metadata" => {
            g.props.get("metadata.name").map(String::as_str) == Some("default")
        }
        "PipeWire:Interface:Node" => {
            matches!(
                class,
                "Audio/Sink" | "Audio/Source" | "Audio/Source/Virtual"
            ) || (detailed && matches!(class, "Stream/Output/Audio" | "Stream/Input/Audio"))
        }
        "PipeWire:Interface:Device" => detailed && class == "Audio/Device",
        _ => false,
    }
}

impl std::fmt::Debug for PwSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PwSubscription")
            .field("detail", &self.detail)
            .field("watched", &self.watched.len())
            .finish_non_exhaustive()
    }
}

impl PwSubscription {
    pub fn connect(detail: MixerDetail) -> io::Result<Self> {
        let mut conn = PwConn::connect()?;
        let globals = collect_globals(&mut conn)?;
        let mut sub = Self {
            conn,
            detail,
            device_proxies: std::collections::HashSet::new(),
            node_proxies: std::collections::HashSet::new(),
            metadata_proxy: None,
            global_to_proxy: HashMap::new(),
            watched: std::collections::HashSet::new(),
        };
        for g in globals.iter().filter(|g| watches(g, detail)) {
            if sub.watched.insert(g.id) {
                sub.bind_watched(g)?;
            }
        }
        // Drain initial state burst so the socket is quiet until a real change occurs.
        sub.conn.sync_until(2, |_| {})?;
        sub.conn.stream.set_nonblocking(true)?;
        Ok(sub)
    }

    fn bind_watched(&mut self, g: &GlobalEntry) -> io::Result<()> {
        match g.iface.as_str() {
            "PipeWire:Interface:Metadata" => {
                let proxy = self.conn.bind_global(
                    g.id,
                    "PipeWire:Interface:Metadata",
                    PW_VERSION_METADATA,
                )?;
                self.metadata_proxy = Some(proxy);
                self.global_to_proxy.insert(g.id, proxy);
            }
            "PipeWire:Interface:Node" => {
                let proxy =
                    self.conn
                        .bind_global(g.id, "PipeWire:Interface:Node", PW_VERSION_NODE)?;
                self.conn.subscribe_params(
                    proxy,
                    NODE_METHOD_SUBSCRIBE_PARAMS,
                    &[SPA_PARAM_PROPS],
                )?;
                self.node_proxies.insert(proxy);
                self.global_to_proxy.insert(g.id, proxy);
            }
            "PipeWire:Interface:Device" => {
                let proxy =
                    self.conn
                        .bind_global(g.id, "PipeWire:Interface:Device", PW_VERSION_DEVICE)?;
                self.conn.subscribe_params(
                    proxy,
                    DEVICE_METHOD_SUBSCRIBE_PARAMS,
                    &[SPA_PARAM_PROFILE, SPA_PARAM_ROUTE],
                )?;
                self.device_proxies.insert(proxy);
                self.global_to_proxy.insert(g.id, proxy);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn next_change(&mut self) -> io::Result<Option<Change>> {
        let mut change = None;
        loop {
            let msg = match self.conn.read_msg() {
                Ok(msg) => msg,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(change),
                Err(e) => return Err(e),
            };
            if self.conn.answer_ping(&msg) {
                continue;
            }
            if self.device_proxies.contains(&msg.id) {
                if msg.opcode == DEVICE_EVENT_PARAM {
                    change = merge_change(change, Some(Change::Card));
                }
                continue;
            }
            if msg.id == REGISTRY_ID {
                // Every PipeWire connection (including Crystal's own
                // short-lived control connections) adds and removes a
                // Client global, and streams add Ports and Links. Only
                // audio devices, nodes, and the default metadata matter;
                // reacting to anything else made a re-read feedback loop.
                match msg.opcode {
                    REGISTRY_EVENT_GLOBAL => {
                        if let Some(g) = parse_global(&msg.body)
                            && watches(&g, self.detail)
                        {
                            if self.watched.len() < MAX_GLOBALS && self.watched.insert(g.id) {
                                let _ = self.bind_watched(&g);
                            }
                            let kind = if g.iface == "PipeWire:Interface:Device" {
                                Change::Card
                            } else {
                                Change::Mixer
                            };
                            change = merge_change(change, Some(kind));
                        }
                    }
                    REGISTRY_EVENT_GLOBAL_REMOVE => {
                        if let Some(id) = read_pod(&msg.body)
                            .and_then(|(pod, _)| pod.struct_fields().first()?.as_int())
                        {
                            let global_id = id as u32;
                            if self.watched.remove(&global_id) {
                                let was_device =
                                    if let Some(proxy) = self.global_to_proxy.remove(&global_id) {
                                        self.node_proxies.remove(&proxy);
                                        if self.metadata_proxy == Some(proxy) {
                                            self.metadata_proxy = None;
                                        }
                                        self.device_proxies.remove(&proxy)
                                    } else {
                                        false
                                    };
                                let kind = if was_device {
                                    Change::Card
                                } else {
                                    Change::Mixer
                                };
                                change = merge_change(change, Some(kind));
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if self.node_proxies.contains(&msg.id) {
                if msg.opcode == NODE_EVENT_PARAM {
                    change = merge_change(change, Some(Change::Mixer));
                }
                continue;
            }
            if Some(msg.id) == self.metadata_proxy && msg.opcode == METADATA_EVENT_PROPERTY {
                change = merge_change(change, Some(Change::Mixer));
            }
        }
    }
}

impl AsFd for PwSubscription {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.conn.stream.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Changes `sub` reports within `window`.
    fn changes_within(sub: &mut PwSubscription, window: Duration) -> usize {
        let deadline = std::time::Instant::now() + window;
        let mut changes = 0;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            let mut fds = [crystal_sys::poll::PollFd::readable(sub.as_fd())];
            if crystal_sys::poll::wait(&mut fds, Some(left)).unwrap() == 0 {
                break;
            }
            if sub.next_change().unwrap().is_some() {
                changes += 1;
            }
        }
        changes
    }

    /// The `set_param` body's param id and object.
    fn set_param_object(body: &[u8]) -> (u32, ObjectPod<'_>) {
        let (pod, rest) = read_pod(body).expect("set_param struct");
        assert!(rest.is_empty());
        assert_eq!(pod.kind, SPA_TYPE_STRUCT);
        let fields = pod.struct_fields();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[1].as_int(), Some(0), "flags");
        let object = fields[2].object_props().expect("param object");
        (fields[0].as_id().expect("param id"), object)
    }

    #[test]
    fn route_volume_sets_the_route_props_and_saves() {
        let change = VolumeChange::Volumes(vec![0.25, 0.5]);
        let body = encode_route_props(7, 3, &change);
        let (id, route) = set_param_object(&body);
        assert_eq!(id, SPA_PARAM_ROUTE);
        assert_eq!(route.obj_type, SPA_TYPE_OBJECT_PARAM_ROUTE);
        let keys: Vec<u32> = route.props.iter().map(|(key, _)| *key).collect();
        assert_eq!(
            keys,
            [
                SPA_PARAM_ROUTE_INDEX,
                SPA_PARAM_ROUTE_DEVICE,
                SPA_PARAM_ROUTE_PROPS,
                SPA_PARAM_ROUTE_SAVE
            ]
        );
        assert_eq!(route.props[0].1.as_int(), Some(7));
        assert_eq!(route.props[1].1.as_int(), Some(3));
        assert_eq!(route.props[3].1.as_bool(), Some(true));
        let props = route.props[2].1.object_props().expect("route props");
        assert_eq!(props.obj_type, SPA_TYPE_OBJECT_PROPS);
        assert_eq!(props.props.len(), 1);
        assert_eq!(props.props[0].0, SPA_PROP_CHANNEL_VOLUMES);
        assert_eq!(props.props[0].1.as_f32_array(), Some(vec![0.25, 0.5]));
        // The route props object carries the Route param id, as
        // pipewire-pulse builds it.
        let inner = route.props[2].1;
        assert_eq!(
            u32::from_ne_bytes(inner.body[4..8].try_into().unwrap()),
            SPA_PARAM_ROUTE
        );
        // The route parses back to its index and device.
        let (pod, _) = read_pod(&body).unwrap();
        assert_eq!(parse_route(pod.struct_fields()[2]), Some((7, 3)));
    }

    #[test]
    fn route_mute_and_node_fallback_encode_the_same_props() {
        let mute = VolumeChange::Mute(true);
        let body = encode_route_props(0, 1, &mute);
        let (_, route) = set_param_object(&body);
        let props = route.props[2].1.object_props().unwrap();
        assert_eq!(props.props[0].0, SPA_PROP_MUTE);
        assert_eq!(props.props[0].1.as_bool(), Some(true));

        let body = encode_node_props(&mute);
        let (id, node) = set_param_object(&body);
        assert_eq!(id, SPA_PARAM_PROPS);
        assert_eq!(node.obj_type, SPA_TYPE_OBJECT_PROPS);
        assert_eq!(node.props.len(), 1);
        assert_eq!(node.props[0].0, SPA_PROP_MUTE);
        assert_eq!(node.props[0].1.as_bool(), Some(true));

        let volumes = VolumeChange::Volumes(vec![1.0]);
        let body = encode_node_props(&volumes);
        let (_, node) = set_param_object(&body);
        assert_eq!(node.props[0].0, SPA_PROP_CHANNEL_VOLUMES);
        assert_eq!(node.props[0].1.as_f32_array(), Some(vec![1.0]));
    }

    #[test]
    fn only_card_nodes_have_a_device_route() {
        // A `pw_node.info` event as the server sends it on bind.
        let info = |props: &[(&str, &str)]| {
            let mut w = PodWriter::new();
            w.struct_pod(|w| {
                w.int(40); // id
                w.int(0); // max input ports
                w.int(1); // max output ports
                w.push_header(8, 7); // change mask (Long)
                w.buf.extend_from_slice(&u64::MAX.to_ne_bytes());
                w.int(0);
                w.int(1);
                w.id(3); // state
                w.none(); // error
                w.struct_pod(|w| {
                    w.int(props.len() as i32);
                    for (key, value) in props {
                        w.string(key);
                        w.string(value);
                    }
                });
                w.struct_pod(|w| w.int(0)); // params
            });
            parse_node_info_props(&w.finish()).expect("node info props")
        };
        let sink = info(&[
            ("node.name", "alsa_output.analog-stereo"),
            ("device.id", "35"),
            ("card.profile.device", "4"),
        ]);
        assert_eq!(sink.len(), 3);
        assert_eq!(node_device_route(&sink), Some((35, 4)));
        // A stream, a virtual sink, or a node missing either key keeps
        // its own Props.
        assert_eq!(node_device_route(&info(&[])), None);
        assert_eq!(node_device_route(&info(&[("device.id", "35")])), None);
        assert_eq!(
            node_device_route(&info(&[("card.profile.device", "4")])),
            None
        );
        // A route of another type is not a route.
        let mut w = PodWriter::new();
        w.object_pod(SPA_TYPE_OBJECT_PARAM_PROFILE, SPA_PARAM_PROFILE, |w| {
            w.prop(SPA_PARAM_ROUTE_INDEX, |w| w.int(1));
            w.prop(SPA_PARAM_ROUTE_DEVICE, |w| w.int(2));
        });
        let bytes = w.finish();
        let (pod, _) = read_pod(&bytes).unwrap();
        assert_eq!(parse_route(pod), None);
    }

    #[test]
    fn cubic_volume_round_trips() {
        for pct in [0u32, 25, 50, 75, 100, 125] {
            let pa = crate::pulse::percent_volume(pct);
            let linear = pa_volume_to_linear(pa);
            let back = linear_to_pa_volume(linear);
            assert!((i64::from(pa) - i64::from(back)).abs() <= 2);
        }
    }

    /// Re-reading the mixer opens a connection, which adds and removes a
    /// Client global. That must not wake a subscriber, or every change
    /// re-reads forever (crystal-shell, pipewire, and wireplumber at full CPU).
    #[test]
    fn own_connections_do_not_wake_a_subscription() {
        if !is_available() {
            return;
        }
        let mixer = read_mixer(MixerDetail::Full).expect("live PipeWire mixer read");
        assert!(!mixer.sinks.is_empty() || !mixer.sources.is_empty());
        let mut sub =
            PwSubscription::connect(MixerDetail::Full).expect("live PipeWire subscription");
        let window = Duration::from_millis(300);
        // The host's own audio (a stream starting, another program's
        // client) also wakes the subscription. Each try first watches a
        // quiet window with no reads; a busy host is tried again, and if
        // it never quiets down the test says so and passes.
        let mut quiet_tries = 0;
        for _ in 0..5 {
            if changes_within(&mut sub, window) > 0 {
                continue;
            }
            quiet_tries += 1;
            for _ in 0..3 {
                read_mixer(MixerDetail::Full).expect("live PipeWire mixer read");
            }
            if changes_within(&mut sub, window) == 0 {
                return;
            }
        }
        if quiet_tries == 0 {
            eprintln!("skipped: the host's PipeWire never went quiet");
            return;
        }
        panic!("control connections woke the subscription in {quiet_tries} quiet tries");
    }

    #[test]
    fn burst_drains_and_hotplug_binds_and_cleans_up() {
        let (client_stream, mut server_stream) = UnixStream::pair().expect("unix socket pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        server_stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .expect("server read timeout");

        let mut sub = PwSubscription {
            conn: PwConn {
                stream: client_stream,
                seq: 0,
                next_proxy: 3,
                inbuf: Vec::new(),
                inpos: 0,
            },
            detail: MixerDetail::Summary,
            device_proxies: std::collections::HashSet::new(),
            node_proxies: std::collections::HashSet::new(),
            metadata_proxy: None,
            global_to_proxy: HashMap::new(),
            watched: std::collections::HashSet::new(),
        };

        let write_frame = |stream: &mut UnixStream, id: u32, opcode: u8, pod: &[u8]| {
            let word1 = ((opcode as u32) << 24) | (pod.len() as u32);
            let mut hdr = [0u8; 16];
            hdr[0..4].copy_from_slice(&id.to_ne_bytes());
            hdr[4..8].copy_from_slice(&word1.to_ne_bytes());
            stream.write_all(&hdr).unwrap();
            stream.write_all(pod).unwrap();
        };

        // Send a burst: a PING followed by a hot-plugged Audio/Sink global.
        let mut ping = PodWriter::new();
        ping.struct_pod(|w| {
            w.int(0);
            w.int(42);
        });
        write_frame(&mut server_stream, CORE_ID, CORE_EVENT_PING, &ping.finish());

        let mut global = PodWriter::new();
        global.struct_pod(|w| {
            w.int(99); // global id
            w.int(0); // perms
            w.string("PipeWire:Interface:Node");
            w.int(PW_VERSION_NODE as i32);
            w.struct_pod(|w| {
                w.int(1);
                w.string("media.class");
                w.string("Audio/Sink");
            });
        });
        write_frame(
            &mut server_stream,
            REGISTRY_ID,
            REGISTRY_EVENT_GLOBAL,
            &global.finish(),
        );

        // One next_change() call must drain the entire burst (not stop on PING).
        assert_eq!(sub.next_change().unwrap(), Some(Change::Mixer));
        assert!(sub.watched.contains(&99));
        let proxy = *sub
            .global_to_proxy
            .get(&99)
            .expect("hot-plugged sink bound to proxy");
        assert!(sub.node_proxies.contains(&proxy));

        // Param update on the hot-plugged proxy must report Change::Mixer.
        let mut param = PodWriter::new();
        param.struct_pod(|w| w.int(0));
        write_frame(&mut server_stream, proxy, NODE_EVENT_PARAM, &param.finish());
        assert_eq!(sub.next_change().unwrap(), Some(Change::Mixer));

        // Removing the global must clean up watched, global_to_proxy, and node_proxies.
        let mut remove = PodWriter::new();
        remove.struct_pod(|w| w.int(99));
        write_frame(
            &mut server_stream,
            REGISTRY_ID,
            REGISTRY_EVENT_GLOBAL_REMOVE,
            &remove.finish(),
        );
        assert_eq!(sub.next_change().unwrap(), Some(Change::Mixer));
        assert!(!sub.watched.contains(&99));
        assert!(!sub.global_to_proxy.contains_key(&99));
        assert!(!sub.node_proxies.contains(&proxy));
    }
}
