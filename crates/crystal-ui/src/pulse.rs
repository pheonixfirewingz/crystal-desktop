//! Minimal bounded PulseAudio-compatible native-protocol client, shared by
//! the shell's Quick Settings and Refract's Sound page: read and set the
//! default sink, and subscribe to its changes so volume updates arrive as
//! descriptor readiness instead of polling.
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::net::UnixStream;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const COMMAND_ERROR: u32 = 0;
const COMMAND_REPLY: u32 = 2;
const COMMAND_AUTH: u32 = 8;
const COMMAND_SET_CLIENT_NAME: u32 = 9;
const COMMAND_GET_SERVER_INFO: u32 = 20;
const COMMAND_GET_SINK_INFO: u32 = 21;
const COMMAND_GET_SINK_INFO_LIST: u32 = 22;
const COMMAND_GET_SOURCE_INFO_LIST: u32 = 24;
const COMMAND_SET_SOURCE_VOLUME: u32 = 38;
const COMMAND_SET_SOURCE_MUTE: u32 = 40;
const COMMAND_SET_DEFAULT_SINK: u32 = 44;
const COMMAND_SET_DEFAULT_SOURCE: u32 = 45;
const SUBSCRIPTION_MASK_SOURCE: u32 = 0x0002;
const MAX_DEVICES: usize = 32;
const COMMAND_SET_SINK_VOLUME: u32 = 36;
const COMMAND_SET_SINK_MUTE: u32 = 39;
const COMMAND_SUBSCRIBE: u32 = 35;
const COMMAND_SUBSCRIBE_EVENT: u32 = 66;
const SUBSCRIPTION_MASK_SINK: u32 = 0x0001;
const SUBSCRIPTION_MASK_SERVER: u32 = 0x0080;
const PROTOCOL_VERSION: u32 = 15;
const INVALID_INDEX: u32 = u32::MAX;
const NORMAL_VOLUME: u32 = 65_536;
const MAX_PACKET: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkState {
    pub index: u32,
    pub name: String,
    pub volumes: Vec<u32>,
    pub muted: bool,
}

impl SinkState {
    pub fn percent(&self) -> u32 {
        if self.volumes.is_empty() {
            return 0;
        }
        let average = self
            .volumes
            .iter()
            .map(|value| u64::from(*value))
            .sum::<u64>()
            / self.volumes.len() as u64;
        ((average * 100 + u64::from(NORMAL_VOLUME) / 2) / u64::from(NORMAL_VOLUME)).min(150) as u32
    }
}

pub fn read_default_sink() -> io::Result<SinkState> {
    Client::connect()?.default_sink()
}

/// A sink or a (non-monitor) source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub index: u32,
    pub name: String,
    /// The human-readable name ("Built-in Audio Analog Stereo").
    pub description: String,
    pub volumes: Vec<u32>,
    pub muted: bool,
}

impl AudioDevice {
    pub fn percent(&self) -> u32 {
        SinkState {
            index: self.index,
            name: String::new(),
            volumes: self.volumes.clone(),
            muted: self.muted,
        }
        .percent()
    }
}

/// Every output and input with the current defaults, read in one
/// connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mixer {
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub default_sink: String,
    pub default_source: String,
}

impl Mixer {
    pub fn read() -> io::Result<Self> {
        let mut client = Client::connect()?;
        let (default_sink, default_source) = client.defaults()?;
        let sinks = client.devices(COMMAND_GET_SINK_INFO_LIST)?;
        let sources = client.devices(COMMAND_GET_SOURCE_INFO_LIST)?;
        Ok(Self {
            sinks,
            sources,
            default_sink,
            default_source,
        })
    }

    pub fn sink(&self) -> Option<&AudioDevice> {
        self.sinks
            .iter()
            .find(|sink| sink.name == self.default_sink)
    }

    pub fn source(&self) -> Option<&AudioDevice> {
        self.sources
            .iter()
            .find(|source| source.name == self.default_source)
    }
}

pub fn set_default_sink(name: &str) -> io::Result<()> {
    set_default(COMMAND_SET_DEFAULT_SINK, name)
}

pub fn set_default_source(name: &str) -> io::Result<()> {
    set_default(COMMAND_SET_DEFAULT_SOURCE, name)
}

fn set_default(command: u32, name: &str) -> io::Result<()> {
    let mut client = Client::connect()?;
    let mut request = Tags::command(command, client.next_tag());
    request.string(name);
    client.request_ack(request)
}

/// Sets every channel of a source to `percent` (0–150) of normal volume.
pub fn set_source_volume(source: &AudioDevice, percent: u32) -> io::Result<()> {
    let target = u64::from(percent.min(150));
    let volume = ((target * u64::from(NORMAL_VOLUME) + 50) / 100) as u32;
    let channels = source.volumes.len().clamp(1, 32);
    let mut client = Client::connect()?;
    let mut request = Tags::command(COMMAND_SET_SOURCE_VOLUME, client.next_tag());
    request.u32(source.index);
    request.null_string();
    request.cvolume(&vec![volume; channels]);
    client.request_ack(request)
}

pub fn set_source_muted(source: &AudioDevice, muted: bool) -> io::Result<()> {
    let mut client = Client::connect()?;
    let mut request = Tags::command(COMMAND_SET_SOURCE_MUTE, client.next_tag());
    request.u32(source.index);
    request.null_string();
    request.boolean(muted);
    client.request_ack(request)
}

pub fn set_muted(state: &SinkState, muted: bool) -> io::Result<()> {
    let mut client = Client::connect()?;
    let mut request = Tags::command(COMMAND_SET_SINK_MUTE, client.next_tag());
    request.u32(state.index);
    request.null_string();
    request.boolean(muted);
    client.request_ack(request)
}

pub fn adjust_volume(state: &SinkState, delta_percent: i32) -> io::Result<()> {
    let current = state.percent() as i32;
    set_volume(state, (current + delta_percent).clamp(0, 150) as u32)
}

/// Sets every channel of the sink to `percent` (0–150) of normal volume.
pub fn set_volume(state: &SinkState, percent: u32) -> io::Result<()> {
    let target = u64::from(percent.min(150));
    let volume = ((target * u64::from(NORMAL_VOLUME) + 50) / 100) as u32;
    let channels = state.volumes.len().clamp(1, 32);
    let mut client = Client::connect()?;
    let mut request = Tags::command(COMMAND_SET_SINK_VOLUME, client.next_tag());
    request.u32(state.index);
    request.null_string();
    request.cvolume(&vec![volume; channels]);
    client.request_ack(request)
}

/// A connection subscribed to sink and server (default-sink) changes.
/// Register it in the poll set; when it is readable, call [`Self::drain`]
/// and re-read the sink if it reports a change.
pub struct Subscription {
    client: Client,
}

impl Subscription {
    pub fn connect() -> io::Result<Self> {
        let mut client = Client::connect()?;
        let mut request = Tags::command(COMMAND_SUBSCRIBE, client.next_tag());
        request.u32(SUBSCRIPTION_MASK_SINK | SUBSCRIPTION_MASK_SOURCE | SUBSCRIPTION_MASK_SERVER);
        client
            .request_ack(request)
            .map_err(|error| contextual("subscribe", error))?;
        Ok(Self { client })
    }

    /// Reads one pending packet (the descriptor was readable) and reports
    /// whether it was a change event. An error means the server went away.
    pub fn drain(&mut self) -> io::Result<bool> {
        let bytes = read_packet(&mut self.client.stream)?;
        let mut packet = TagReader::new(bytes);
        Ok(packet.u32()? == COMMAND_SUBSCRIBE_EVENT)
    }
}

impl AsFd for Subscription {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.client.stream.as_fd()
    }
}

struct Client {
    stream: UnixStream,
    tag: u32,
}

impl Client {
    fn connect() -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path()?)?;
        stream.set_read_timeout(Some(Duration::from_millis(120)))?;
        stream.set_write_timeout(Some(Duration::from_millis(120)))?;
        let mut client = Self { stream, tag: 1 };
        let mut auth = Tags::command(COMMAND_AUTH, client.next_tag());
        auth.u32(PROTOCOL_VERSION);
        auth.arbitrary(&read_cookie());
        let mut reply = client
            .request_auth(auth)
            .map_err(|error| contextual("authenticate", error))?;
        let _server_version = reply.u32()?;
        let mut identify = Tags::command(COMMAND_SET_CLIENT_NAME, client.next_tag());
        identify.proplist_string("application.name", "Crystal Shell");
        let mut reply = client
            .request(identify)
            .map_err(|error| contextual("set client name", error))?;
        let _client_index = reply.u32()?;
        Ok(client)
    }

    fn next_tag(&mut self) -> u32 {
        let tag = self.tag;
        self.tag = self.tag.wrapping_add(1).max(1);
        tag
    }

    fn default_sink(&mut self) -> io::Result<SinkState> {
        let tag = self.next_tag();
        let mut server = self
            .request(Tags::command(COMMAND_GET_SERVER_INFO, tag))
            .map_err(|error| contextual("get server info", error))?;
        server.string()?;
        server.string()?;
        server.string()?;
        server.string()?;
        server.sample_spec()?;
        let name = server
            .string()?
            .ok_or_else(|| invalid("server has no default sink"))?;

        let tag = self.next_tag();
        let mut request = Tags::command(COMMAND_GET_SINK_INFO, tag);
        request.u32(INVALID_INDEX);
        request.string(&name);
        let mut sink = self
            .request(request)
            .map_err(|error| contextual("get default sink", error))?;
        let index = sink.u32()?;
        let actual_name = sink.string()?.ok_or_else(|| invalid("sink has no name"))?;
        sink.string()?;
        sink.sample_spec()?;
        sink.channel_map()?;
        sink.u32()?;
        let volumes = sink.cvolume()?;
        let muted = sink.boolean()?;
        Ok(SinkState {
            index,
            name: actual_name,
            volumes,
            muted,
        })
    }

    fn defaults(&mut self) -> io::Result<(String, String)> {
        let tag = self.next_tag();
        let mut server = self
            .request(Tags::command(COMMAND_GET_SERVER_INFO, tag))
            .map_err(|error| contextual("get server info", error))?;
        for _ in 0..4 {
            server.string()?;
        }
        server.sample_spec()?;
        let sink = server.string()?.unwrap_or_default();
        let source = server.string()?.unwrap_or_default();
        Ok((sink, source))
    }

    /// Reads a sink or source list. Both share the protocol-15 layout;
    /// monitor sources are left out.
    fn devices(&mut self, command: u32) -> io::Result<Vec<AudioDevice>> {
        let tag = self.next_tag();
        let mut reply = self
            .request(Tags::command(command, tag))
            .map_err(|error| contextual("list devices", error))?;
        let mut devices = Vec::new();
        while !reply.at_end() {
            let index = reply.u32()?;
            let name = reply.string()?.unwrap_or_default();
            let description = reply.string()?.unwrap_or_default();
            reply.sample_spec()?;
            reply.channel_map()?;
            reply.u32()?; // owner module
            let volumes = reply.cvolume()?;
            let muted = reply.boolean()?;
            let monitor = reply.u32()?; // a sink's monitor, or a source's monitored sink
            reply.string()?;
            reply.usec()?; // latency
            reply.string()?; // driver
            reply.u32()?; // flags
            reply.proplist()?;
            reply.usec()?; // configured latency
            reply.volume()?; // base volume
            reply.u32()?; // state
            reply.u32()?; // volume steps
            reply.u32()?; // card
            let is_monitor = command == COMMAND_GET_SOURCE_INFO_LIST && monitor != INVALID_INDEX;
            if !is_monitor && devices.len() < MAX_DEVICES {
                devices.push(AudioDevice {
                    index,
                    name,
                    description: description.chars().take(96).collect(),
                    volumes,
                    muted,
                });
            }
        }
        Ok(devices)
    }

    fn request_ack(&mut self, request: Tags) -> io::Result<()> {
        self.request(request).map(|_| ())
    }

    fn request(&mut self, request: Tags) -> io::Result<TagReader> {
        let expected_tag = request.tag;
        write_packet(&mut self.stream, &request.bytes)?;
        self.read_reply(expected_tag)
    }

    fn request_auth(&mut self, request: Tags) -> io::Result<TagReader> {
        let expected_tag = request.tag;
        write_packet_with_credentials(&self.stream, &request.bytes)?;
        self.read_reply(expected_tag)
    }

    fn read_reply(&mut self, expected_tag: u32) -> io::Result<TagReader> {
        let bytes = read_packet(&mut self.stream)?;
        let mut reply = TagReader::new(bytes);
        let command = reply.u32()?;
        let tag = reply.u32()?;
        if tag != expected_tag {
            return Err(invalid("PulseAudio reply tag mismatch"));
        }
        if command == COMMAND_ERROR {
            let code = reply.u32().unwrap_or(u32::MAX);
            return Err(io::Error::other(format!("PulseAudio error {code}")));
        }
        if command != COMMAND_REPLY {
            return Err(invalid("unexpected PulseAudio command"));
        }
        Ok(reply)
    }
}

fn write_packet_with_credentials(stream: &UnixStream, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PACKET {
        return Err(invalid("PulseAudio request exceeds limit"));
    }
    let mut packet = vec![0u8; 20];
    packet[0..4].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    packet[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
    packet.extend_from_slice(payload);
    let sent = crystal_sys::net::send_with_credentials(stream, &packet)?;
    if sent != packet.len() {
        Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "partial PulseAudio sendmsg",
        ))
    } else {
        Ok(())
    }
}

fn socket_path() -> io::Result<PathBuf> {
    if let Some(server) = std::env::var_os("PULSE_SERVER") {
        let server = server.to_string_lossy();
        if let Some(path) = server.strip_prefix("unix:") {
            return Ok(PathBuf::from(path));
        }
        if server.starts_with('/') {
            return Ok(PathBuf::from(server.as_ref()));
        }
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Crystal supports Unix PulseAudio sockets only",
        ));
    }
    let runtime = std::env::var_os("PULSE_RUNTIME_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR").map(|path| PathBuf::from(path).join("pulse"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "PulseAudio runtime is unset"))?;
    Ok(runtime.join("native"))
}

fn read_cookie() -> [u8; 256] {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var_os("PULSE_COOKIE") {
        paths.push(PathBuf::from(path));
    }
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config).join("pulse/cookie"));
    } else if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".config/pulse/cookie"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".pulse-cookie"));
    }
    paths
        .into_iter()
        .find_map(|path| cookie_at(&path))
        .unwrap_or([0; 256])
}

fn cookie_at(path: &Path) -> Option<[u8; 256]> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut cookie = [0; 256];
    file.read_exact(&mut cookie).ok()?;
    Some(cookie)
}

fn write_packet(stream: &mut UnixStream, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PACKET {
        return Err(invalid("PulseAudio request exceeds limit"));
    }
    let mut header = [0u8; 20];
    header[0..4].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    header[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
    stream.write_all(&header)?;
    stream.write_all(payload)
}

fn read_packet(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 20];
    stream.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header[0..4].try_into().unwrap()) as usize;
    let channel = u32::from_be_bytes(header[4..8].try_into().unwrap());
    let flags = u32::from_be_bytes(header[16..20].try_into().unwrap());
    if length > MAX_PACKET || channel != u32::MAX || flags != 0 {
        return Err(invalid("invalid PulseAudio packet descriptor"));
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

struct Tags {
    bytes: Vec<u8>,
    tag: u32,
}

impl Tags {
    fn command(command: u32, tag: u32) -> Self {
        let mut tags = Self {
            bytes: Vec::new(),
            tag,
        };
        tags.u32(command);
        tags.u32(tag);
        tags
    }
    fn u32(&mut self, value: u32) {
        self.bytes.push(b'L');
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }
    fn string(&mut self, value: &str) {
        self.bytes.push(b't');
        self.bytes.extend_from_slice(value.as_bytes());
        self.bytes.push(0);
    }
    fn null_string(&mut self) {
        self.bytes.push(b'N');
    }
    fn arbitrary(&mut self, value: &[u8]) {
        self.bytes.push(b'x');
        self.bytes
            .extend_from_slice(&(value.len() as u32).to_be_bytes());
        self.bytes.extend_from_slice(value);
    }
    fn boolean(&mut self, value: bool) {
        self.bytes.push(if value { b'1' } else { b'0' });
    }
    fn cvolume(&mut self, values: &[u32]) {
        self.bytes.push(b'v');
        self.bytes.push(values.len() as u8);
        values
            .iter()
            .for_each(|value| self.bytes.extend_from_slice(&value.to_be_bytes()));
    }
    fn proplist_string(&mut self, key: &str, value: &str) {
        self.bytes.push(b'P');
        self.string(key);
        self.u32((value.len() + 1) as u32);
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        self.arbitrary(&bytes);
        self.null_string();
    }
}

struct TagReader {
    bytes: Vec<u8>,
    offset: usize,
}

impl TagReader {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, offset: 0 }
    }
    fn byte(&mut self) -> io::Result<u8> {
        let byte = *self
            .bytes
            .get(self.offset)
            .ok_or_else(|| invalid("truncated tag"))?;
        self.offset += 1;
        Ok(byte)
    }
    fn raw_u32(&mut self) -> io::Result<u32> {
        let end = self
            .offset
            .checked_add(4)
            .ok_or_else(|| invalid("tag overflow"))?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| invalid("truncated u32"))?;
        self.offset = end;
        Ok(u32::from_be_bytes(bytes.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        if self.byte()? != b'L' {
            return Err(invalid("expected u32 tag"));
        }
        self.raw_u32()
    }
    fn string(&mut self) -> io::Result<Option<String>> {
        match self.byte()? {
            b'N' => Ok(None),
            b't' => {
                let rest = &self.bytes[self.offset..];
                let length = rest
                    .iter()
                    .position(|byte| *byte == 0)
                    .ok_or_else(|| invalid("unterminated string"))?;
                let value = std::str::from_utf8(&rest[..length])
                    .map_err(|_| invalid("non-UTF-8 string"))?
                    .to_owned();
                self.offset += length + 1;
                Ok(Some(value))
            }
            _ => Err(invalid("expected string tag")),
        }
    }
    fn sample_spec(&mut self) -> io::Result<()> {
        if self.byte()? != b'a' {
            return Err(invalid("expected sample spec"));
        }
        self.byte()?;
        let channels = self.byte()?;
        if channels == 0 || channels > 32 {
            return Err(invalid("invalid channel count"));
        }
        self.raw_u32().map(|_| ())
    }
    fn channel_map(&mut self) -> io::Result<()> {
        if self.byte()? != b'm' {
            return Err(invalid("expected channel map"));
        }
        let channels = usize::from(self.byte()?);
        if channels == 0 || channels > 32 || self.offset + channels > self.bytes.len() {
            return Err(invalid("invalid channel map"));
        }
        self.offset += channels;
        Ok(())
    }
    fn cvolume(&mut self) -> io::Result<Vec<u32>> {
        if self.byte()? != b'v' {
            return Err(invalid("expected volume"));
        }
        let channels = usize::from(self.byte()?);
        if channels == 0 || channels > 32 {
            return Err(invalid("invalid volume channels"));
        }
        (0..channels).map(|_| self.raw_u32()).collect()
    }
    fn at_end(&self) -> bool {
        self.offset >= self.bytes.len()
    }
    fn usec(&mut self) -> io::Result<u64> {
        if self.byte()? != b'U' {
            return Err(invalid("expected usec"));
        }
        let high = u64::from(self.raw_u32()?);
        Ok(high << 32 | u64::from(self.raw_u32()?))
    }
    fn volume(&mut self) -> io::Result<u32> {
        if self.byte()? != b'V' {
            return Err(invalid("expected volume"));
        }
        self.raw_u32()
    }
    fn arbitrary(&mut self) -> io::Result<()> {
        if self.byte()? != b'x' {
            return Err(invalid("expected arbitrary data"));
        }
        let length = self.raw_u32()? as usize;
        if self.offset + length > self.bytes.len() {
            return Err(invalid("truncated arbitrary data"));
        }
        self.offset += length;
        Ok(())
    }
    /// Skips a property list: key, length, value triples ending in `N`.
    fn proplist(&mut self) -> io::Result<()> {
        if self.byte()? != b'P' {
            return Err(invalid("expected property list"));
        }
        for _ in 0..4096 {
            if self.string()?.is_none() {
                return Ok(());
            }
            self.u32()?;
            self.arbitrary()?;
        }
        Err(invalid("property list too long"))
    }
    fn boolean(&mut self) -> io::Result<bool> {
        match self.byte()? {
            b'1' => Ok(true),
            b'0' => Ok(false),
            _ => Err(invalid("expected boolean")),
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn contextual(action: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("PulseAudio {action}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_sink_prefix_parses_and_volume_is_normalized() {
        let mut tags = Tags::command(COMMAND_REPLY, 7);
        tags.u32(4);
        tags.string("sink.main");
        tags.string("Speakers");
        tags.bytes.extend_from_slice(&[b'a', 3, 2]);
        tags.bytes.extend_from_slice(&48_000u32.to_be_bytes());
        tags.bytes.extend_from_slice(&[b'm', 2, 1, 2]);
        tags.u32(9);
        tags.cvolume(&[NORMAL_VOLUME, NORMAL_VOLUME / 2]);
        tags.boolean(false);
        let mut reader = TagReader::new(tags.bytes);
        assert_eq!(reader.u32().unwrap(), COMMAND_REPLY);
        assert_eq!(reader.u32().unwrap(), 7);
        assert_eq!(reader.u32().unwrap(), 4);
        assert_eq!(reader.string().unwrap().as_deref(), Some("sink.main"));
        assert_eq!(reader.string().unwrap().as_deref(), Some("Speakers"));
        reader.sample_spec().unwrap();
        reader.channel_map().unwrap();
        assert_eq!(reader.u32().unwrap(), 9);
        let state = SinkState {
            index: 4,
            name: "sink.main".into(),
            volumes: reader.cvolume().unwrap(),
            muted: reader.boolean().unwrap(),
        };
        assert_eq!(state.percent(), 75);
    }

    #[test]
    fn rejects_oversized_and_malformed_tag_data() {
        let mut reader = TagReader::new(vec![b'v', 33]);
        assert!(reader.cvolume().is_err());
        let mut reader = TagReader::new(vec![b't', b'x']);
        assert!(reader.string().is_err());
    }

    #[test]
    #[ignore = "requires a live PulseAudio-compatible session socket"]
    fn live_mixer_lists_devices() {
        let mixer = Mixer::read().expect("read the live mixer");
        eprintln!("{mixer:#?}");
        assert!(mixer.sink().is_some());
    }

    #[test]
    #[ignore = "requires a live PulseAudio-compatible session socket"]
    fn live_default_sink_query_is_read_only() {
        let state = read_default_sink().expect("query the live default sink");
        assert!(!state.name.is_empty());
        assert!(!state.volumes.is_empty());
        assert!(state.volumes.len() <= 32);
    }
}
