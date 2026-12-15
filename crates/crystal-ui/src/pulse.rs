//! Minimal bounded PulseAudio-compatible native-protocol client, shared by
//! the shell's Quick Settings and Refract's Sound page: read and set the
//! default sink, and subscribe to its changes so volume updates arrive as
//! descriptor readiness instead of polling. Refract also reads app streams,
//! the apps recording, and card profiles, and can run a peak-detect record
//! stream as a microphone level meter. Short event sounds go through the
//! server's sample cache: uploaded once, then played by name.
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::net::UnixStream;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const COMMAND_ERROR: u32 = 0;
const COMMAND_CREATE_RECORD_STREAM: u32 = 5;
const COMMAND_GET_SINK_INPUT_INFO_LIST: u32 = 30;
const COMMAND_GET_SOURCE_OUTPUT_INFO_LIST: u32 = 32;
const COMMAND_SET_SINK_INPUT_VOLUME: u32 = 37;
const COMMAND_RECORD_STREAM_KILLED: u32 = 65;
const COMMAND_SET_SINK_INPUT_MUTE: u32 = 69;
const COMMAND_GET_CARD_INFO_LIST: u32 = 89;
const COMMAND_SET_CARD_PROFILE: u32 = 90;
const SUBSCRIPTION_MASK_SINK_INPUT: u32 = 0x0004;
const SUBSCRIPTION_MASK_SOURCE_OUTPUT: u32 = 0x0008;
const SUBSCRIPTION_MASK_CARD: u32 = 0x0200;
/// The subscription event's facility bits, and the card facility.
const FACILITY_MASK: u32 = 0x000f;
const FACILITY_CARD: u32 = 9;
/// Card lists are read at this version for each profile's availability.
/// Every other request stays at [`PROTOCOL_VERSION`].
const CARD_PROTOCOL_VERSION: u32 = 29;
const MAX_STREAMS: usize = 16;
const MAX_CARDS: usize = 8;
const MAX_PROFILES: usize = 32;
/// Every Crystal connection names itself this; its own streams (event
/// sounds, the level meter) are left out of the app lists.
const CLIENT_NAME: &str = "Crystal Shell";
const COMMAND_REPLY: u32 = 2;
const COMMAND_AUTH: u32 = 8;
const COMMAND_CREATE_UPLOAD_STREAM: u32 = 15;
const COMMAND_FINISH_UPLOAD_STREAM: u32 = 17;
const COMMAND_PLAY_SAMPLE: u32 = 18;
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
/// `PA_ERR_NOENTITY`: the named sample is not in the cache.
const ERROR_NO_ENTITY: u32 = 5;
/// `PA_SAMPLE_S16LE`.
const FORMAT_S16LE: u8 = 3;
/// `PA_SAMPLE_FLOAT32LE`.
const FORMAT_FLOAT32LE: u8 = 5;
/// Peak values per second from the level meter's record stream.
const METER_RATE: u32 = 25;
/// `PA_FLAG_SHMDATA`: a memblock descriptor that points into shared memory.
const FLAG_SHMDATA: u32 = 0x8000_0000;
/// `PA_CHANNEL_POSITION_MONO`.
const POSITION_MONO: u8 = 0;
/// Sample rate of uploaded event sounds.
pub const SOUND_RATE: u32 = 48_000;
/// Longest event sound (one second of mono S16).
pub const MAX_SOUND_SAMPLES: usize = SOUND_RATE as usize;
/// Memblock size used for uploads; the server's tile size is 64 KiB.
const UPLOAD_CHUNK: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkState {
    pub index: u32,
    pub name: String,
    pub volumes: Vec<u32>,
    pub muted: bool,
}

impl SinkState {
    /// The loudest channel in percent of normal, as PulseAudio mixers show
    /// it: a balance shift lowers one side without moving the level.
    pub fn percent(&self) -> u32 {
        volume_percent(&self.volumes)
    }
}

fn volume_percent(volumes: &[u32]) -> u32 {
    let loudest = u64::from(volumes.iter().copied().max().unwrap_or(0));
    ((loudest * 100 + u64::from(NORMAL_VOLUME) / 2) / u64::from(NORMAL_VOLUME)).min(150) as u32
}

/// Every channel scaled so the loudest is at `percent` (0–150) of normal,
/// keeping the balance between them. Silent channels all take the level.
fn scaled_volumes(volumes: &[u32], percent: u32) -> Vec<u32> {
    let target = percent_volume(percent);
    let loudest = volumes.iter().copied().max().unwrap_or(0);
    if loudest == 0 {
        return vec![target; volumes.len().clamp(1, 32)];
    }
    volumes
        .iter()
        .take(32)
        .map(|&volume| {
            ((u64::from(volume) * u64::from(target) + u64::from(loudest) / 2) / u64::from(loudest))
                as u32
        })
        .collect()
}

/// `PA_CHANNEL_POSITION_*` values on the left and right.
fn side(position: u8) -> Option<bool> {
    match position {
        1 | 5 | 8 | 10 | 45 | 48 => Some(false),
        2 | 6 | 9 | 11 | 46 | 49 => Some(true),
        _ => None,
    }
}

/// Mean volume of the channels on one side.
fn side_volume(volumes: &[u32], positions: &[u8], right: bool) -> Option<u64> {
    let side: Vec<u64> = volumes
        .iter()
        .zip(positions)
        .filter(|(_, position)| side(**position) == Some(right))
        .map(|(volume, _)| u64::from(*volume))
        .collect();
    (!side.is_empty()).then(|| side.iter().sum::<u64>() / side.len() as u64)
}

/// Volumes with the balance moved to `balance` (−100 left … 100 right),
/// keeping the loudest side's level. `None` without both sides.
fn balanced_volumes(volumes: &[u32], positions: &[u8], balance: i32) -> Option<Vec<u32>> {
    side_volume(volumes, positions, false)?;
    side_volume(volumes, positions, true)?;
    let loudest = u64::from(volumes.iter().copied().max().unwrap_or(0));
    let balance = i64::from(balance.clamp(-100, 100));
    let quieter = (loudest * (100 - balance.unsigned_abs()) + 50) / 100;
    let (left, right) = if balance > 0 {
        (quieter, loudest)
    } else {
        (loudest, quieter)
    };
    Some(
        volumes
            .iter()
            .zip(positions)
            .map(|(_, position)| match side(*position) {
                Some(false) => left as u32,
                Some(true) => right as u32,
                None => loudest as u32,
            })
            .collect(),
    )
}

/// Active audio backend selected in priority order: newest available first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioBackend {
    PipeWire,
    PulseAudio,
    Alsa,
}

/// Reports the newest audio backend currently available on this system.
pub fn active_backend() -> Option<AudioBackend> {
    if crate::pipewire::is_available() {
        Some(AudioBackend::PipeWire)
    } else if socket_path().is_ok_and(|p| p.exists()) {
        Some(AudioBackend::PulseAudio)
    } else if crystal_sys::alsa::cards().is_ok() {
        Some(AudioBackend::Alsa)
    } else {
        None
    }
}

fn alsa_mixer() -> io::Result<Mixer> {
    let cards = crystal_sys::alsa::cards()?;
    let mut mixer = Mixer::default();
    for card in cards {
        if card.has_playback {
            let vol = percent_volume(card.playback_percent);
            if mixer.default_sink.is_empty() {
                mixer.default_sink = card.name.clone();
            }
            mixer.sinks.push(AudioDevice {
                index: card.card,
                name: card.name.clone(),
                description: card.description.clone(),
                volumes: vec![vol, vol],
                positions: vec![1, 2],
                muted: card.playback_muted,
            });
        }
        if card.has_capture {
            let vol = percent_volume(card.capture_percent);
            if mixer.default_source.is_empty() {
                mixer.default_source = card.name.clone();
            }
            mixer.sources.push(AudioDevice {
                index: card.card,
                name: card.name,
                description: card.description,
                volumes: vec![vol, vol],
                positions: vec![1, 2],
                muted: card.capture_muted,
            });
        }
    }
    Ok(mixer)
}

fn alsa_default_sink() -> io::Result<SinkState> {
    let cards = crystal_sys::alsa::cards()?;
    let card = cards
        .into_iter()
        .find(|c| c.has_playback)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no ALSA playback mixer"))?;
    let vol = percent_volume(card.playback_percent);
    Ok(SinkState {
        index: card.card,
        name: card.name,
        volumes: vec![vol, vol],
        muted: card.playback_muted,
    })
}

pub fn read_default_sink() -> io::Result<SinkState> {
    if crate::pipewire::is_available()
        && let Ok(state) = crate::pipewire::read_default_sink()
    {
        return Ok(state);
    }
    with_control(Client::default_sink).or_else(|_| alsa_default_sink())
}

/// A sink or a (non-monitor) source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub index: u32,
    pub name: String,
    /// The human-readable name ("Built-in Audio Analog Stereo").
    pub description: String,
    pub volumes: Vec<u32>,
    /// `PA_CHANNEL_POSITION_*` of each entry in `volumes`.
    pub positions: Vec<u8>,
    pub muted: bool,
}

impl AudioDevice {
    pub fn percent(&self) -> u32 {
        volume_percent(&self.volumes)
    }

    /// −100 (all left) … 100 (all right), or `None` without both sides.
    pub fn balance(&self) -> Option<i32> {
        let left = side_volume(&self.volumes, &self.positions, false)?;
        let right = side_volume(&self.volumes, &self.positions, true)?;
        let balance = match left.cmp(&right) {
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Less => 100 - (left * 100 + right / 2) / right,
            std::cmp::Ordering::Greater => (right * 100 + left / 2) / left,
        } as i32;
        Some(if left > right { balance - 100 } else { balance })
    }
}

/// An app's playback stream (a sink input).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stream {
    pub index: u32,
    /// The app's name, or the stream's when the app gives none.
    pub app: String,
    pub volumes: Vec<u32>,
    pub muted: bool,
}

impl Stream {
    pub fn percent(&self) -> u32 {
        volume_percent(&self.volumes)
    }
}

/// A sound card and its profiles ("Analog Stereo Duplex", "Headset").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub index: u32,
    pub name: String,
    pub description: String,
    /// `(name, description)` of each profile that can be chosen now.
    pub profiles: Vec<(String, String)>,
    pub active: String,
}

impl Card {
    pub fn active_description(&self) -> &str {
        self.profiles
            .iter()
            .find(|(name, _)| *name == self.active)
            .map_or(self.active.as_str(), |(_, description)| description)
    }
}

/// Every output and input with the current defaults, read in one
/// connection. [`Self::read_detailed`] also lists app streams and the apps
/// recording.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mixer {
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub default_sink: String,
    pub default_source: String,
    /// Apps playing sound, without Crystal's own event sounds.
    pub streams: Vec<Stream>,
    /// Names of the apps recording from a microphone, without Crystal's
    /// level meter.
    pub recorders: Vec<String>,
}

impl Mixer {
    pub fn read() -> io::Result<Self> {
        if crate::pipewire::is_available()
            && let Ok(mixer) = crate::pipewire::read_mixer(crate::pipewire::MixerDetail::Summary)
        {
            return Ok(mixer);
        }
        with_control(|client| client.mixer(false)).or_else(|_| alsa_mixer())
    }

    pub fn read_detailed() -> io::Result<Self> {
        if crate::pipewire::is_available()
            && let Ok(mixer) = crate::pipewire::read_mixer(crate::pipewire::MixerDetail::Full)
        {
            return Ok(mixer);
        }
        with_control(|client| client.mixer(true)).or_else(|_| alsa_mixer())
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
    if crate::pipewire::is_available()
        && crate::pipewire::set_default("default.configured.audio.sink", name).is_ok()
    {
        return Ok(());
    }
    set_default(COMMAND_SET_DEFAULT_SINK, name)
}

pub fn set_default_source(name: &str) -> io::Result<()> {
    if crate::pipewire::is_available()
        && crate::pipewire::set_default("default.configured.audio.source", name).is_ok()
    {
        return Ok(());
    }
    set_default(COMMAND_SET_DEFAULT_SOURCE, name)
}

fn set_default(command: u32, name: &str) -> io::Result<()> {
    with_control(|client| {
        let mut request = Tags::command(command, client.next_tag());
        request.string(name);
        client.request_ack(request)
    })
}

/// Sets a source's loudest channel to `percent` (0–150) of normal volume,
/// keeping its balance.
pub fn set_source_volume(source: &AudioDevice, percent: u32) -> io::Result<()> {
    let volumes = scaled_volumes(&source.volumes, percent);
    if crate::pipewire::is_available()
        && crate::pipewire::set_node_volumes(source.index, &volumes).is_ok()
    {
        return Ok(());
    }
    set_device_volumes(COMMAND_SET_SOURCE_VOLUME, source.index, &volumes)
        .or_else(|_| crystal_sys::alsa::set_capture_volume(source.index, percent))
}

/// Moves a sink's balance to `balance` (−100 left … 100 right). A sink
/// without both a left and a right channel is left alone.
pub fn set_sink_balance(sink: &AudioDevice, balance: i32) -> io::Result<()> {
    match balanced_volumes(&sink.volumes, &sink.positions, balance) {
        Some(volumes) => {
            if crate::pipewire::is_available()
                && crate::pipewire::set_node_volumes(sink.index, &volumes).is_ok()
            {
                return Ok(());
            }
            set_device_volumes(COMMAND_SET_SINK_VOLUME, sink.index, &volumes)
        }
        None => Ok(()),
    }
}

fn set_device_volumes(command: u32, index: u32, volumes: &[u32]) -> io::Result<()> {
    with_control(|client| {
        let mut request = Tags::command(command, client.next_tag());
        request.u32(index);
        request.null_string();
        request.cvolume(volumes);
        client.request_ack(request)
    })
}

/// Sets an app stream's loudest channel to `percent` (0–150) of normal.
pub fn set_stream_volume(stream: &Stream, percent: u32) -> io::Result<()> {
    let volumes = scaled_volumes(&stream.volumes, percent);
    if crate::pipewire::is_available()
        && crate::pipewire::set_node_volumes(stream.index, &volumes).is_ok()
    {
        return Ok(());
    }
    with_control(|client| {
        let mut request = Tags::command(COMMAND_SET_SINK_INPUT_VOLUME, client.next_tag());
        request.u32(stream.index);
        request.cvolume(&volumes);
        client.request_ack(request)
    })
}

pub fn set_stream_muted(stream: &Stream, muted: bool) -> io::Result<()> {
    if crate::pipewire::is_available()
        && crate::pipewire::set_node_muted(stream.index, muted).is_ok()
    {
        return Ok(());
    }
    with_control(|client| {
        let mut request = Tags::command(COMMAND_SET_SINK_INPUT_MUTE, client.next_tag());
        request.u32(stream.index);
        request.boolean(muted);
        client.request_ack(request)
    })
}

/// Lists the sound cards with more than one profile to choose from. It
/// takes its own connection at a newer protocol version (profile
/// availability arrived in version 29), so read it only when cards change.
pub fn read_cards() -> io::Result<Vec<Card>> {
    if crate::pipewire::is_available()
        && let Ok(cards) = crate::pipewire::read_cards()
    {
        return Ok(cards);
    }
    let mut client = match Client::connect_version(CARD_PROTOCOL_VERSION) {
        Ok(client) => client,
        Err(_) if crystal_sys::alsa::cards().is_ok() => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    if client.version < CARD_PROTOCOL_VERSION {
        return Ok(Vec::new());
    }
    client.cards()
}

pub fn set_card_profile(card: &Card, profile: &str) -> io::Result<()> {
    if crate::pipewire::is_available()
        && crate::pipewire::set_card_profile(card.index, profile).is_ok()
    {
        return Ok(());
    }
    with_control(|client| {
        let mut request = Tags::command(COMMAND_SET_CARD_PROFILE, client.next_tag());
        request.u32(card.index);
        request.null_string();
        request.string(profile);
        client.request_ack(request)
    })
}

pub fn set_source_muted(source: &AudioDevice, muted: bool) -> io::Result<()> {
    if crate::pipewire::is_available()
        && crate::pipewire::set_node_muted(source.index, muted).is_ok()
    {
        return Ok(());
    }
    with_control(|client| {
        let mut request = Tags::command(COMMAND_SET_SOURCE_MUTE, client.next_tag());
        request.u32(source.index);
        request.null_string();
        request.boolean(muted);
        client.request_ack(request)
    })
    .or_else(|_| crystal_sys::alsa::set_capture_muted(source.index, muted))
}

pub fn set_muted(state: &SinkState, muted: bool) -> io::Result<()> {
    if crate::pipewire::is_available()
        && crate::pipewire::set_node_muted(state.index, muted).is_ok()
    {
        return Ok(());
    }
    with_control(|client| {
        let mut request = Tags::command(COMMAND_SET_SINK_MUTE, client.next_tag());
        request.u32(state.index);
        request.null_string();
        request.boolean(muted);
        client.request_ack(request)
    })
    .or_else(|_| crystal_sys::alsa::set_playback_muted(state.index, muted))
}

pub fn adjust_volume(state: &SinkState, delta_percent: i32) -> io::Result<()> {
    let current = state.percent() as i32;
    set_volume(state, (current + delta_percent).clamp(0, 150) as u32)
}

/// The raw channel volume for `percent` (0–150) of normal.
pub fn percent_volume(percent: u32) -> u32 {
    let target = u64::from(percent.min(150));
    ((target * u64::from(NORMAL_VOLUME) + 50) / 100) as u32
}

/// Sets the sink's loudest channel to `percent` (0–150) of normal volume,
/// keeping its balance.
pub fn set_volume(state: &SinkState, percent: u32) -> io::Result<()> {
    let volumes = scaled_volumes(&state.volumes, percent);
    if crate::pipewire::is_available()
        && crate::pipewire::set_node_volumes(state.index, &volumes).is_ok()
    {
        return Ok(());
    }
    set_device_volumes(COMMAND_SET_SINK_VOLUME, state.index, &volumes)
        .or_else(|_| crystal_sys::alsa::set_playback_volume(state.index, percent))
}

/// Plays the cached sample `name` on the default sink, first uploading
/// `samples` (mono S16 at [`SOUND_RATE`]) when the server does not have it.
/// `samples` is only called on that first play. Names should carry a
/// version so a changed sound is uploaded again.
pub fn play_sound(name: &str, samples: impl FnOnce() -> Vec<i16>) -> io::Result<()> {
    let mut client = Client::connect()?;
    match client.play_sample(name) {
        Err(error) if is_no_entity(&error) => {
            let samples = samples();
            client.upload_sample(name, &samples)?;
            client.play_sample(name)
        }
        result => result,
    }
}

thread_local! {
    /// The control connection, kept between requests: a volume drag sends
    /// one request per step, and a fresh connection costs three round trips
    /// (connect, authenticate, name) first. Nothing is subscribed on it, so
    /// the server never writes unprompted and it needs no polling.
    static CONTROL: std::cell::RefCell<Option<Client>> = const { std::cell::RefCell::new(None) };
}

/// Runs `request` on the control connection, connecting on first use. A
/// kept connection that fails other than with a server error (the server
/// restarted, or a reply went missing) is replaced and the request retried
/// once; every request sent this way is idempotent.
fn with_control<T>(mut request: impl FnMut(&mut Client) -> io::Result<T>) -> io::Result<T> {
    CONTROL.with(|control| {
        let mut control = control.borrow_mut();
        if let Some(client) = control.as_mut() {
            match request(client) {
                Err(error) if !is_server_error(&error) => *control = None,
                result => return result,
            }
        }
        let mut client = Client::connect()?;
        let result = request(&mut client);
        if result.as_ref().is_ok() || result.as_ref().is_err_and(is_server_error) {
            *control = Some(client);
        }
        result
    })
}

/// Whether `error` is the server refusing a request (the connection is
/// still in step) rather than a transport or protocol failure.
fn is_server_error(error: &io::Error) -> bool {
    error.to_string().contains("PulseAudio error ")
}

fn is_no_entity(error: &io::Error) -> bool {
    error
        .to_string()
        .ends_with(&format!("PulseAudio error {ERROR_NO_ENTITY}"))
}

/// A connection subscribed to audio device/mixer changes (PipeWire native,
/// PulseAudio native, or kernel ALSA control events). Register it in the poll
/// set; when it is readable, call [`Self::drain`] or [`Self::next_change`].
pub struct Subscription {
    inner: SubscriptionInner,
}

enum SubscriptionInner {
    PipeWire(Box<crate::pipewire::PwSubscription>),
    Pulse(Client),
    Alsa(crystal_sys::alsa::ControlMonitor),
}

/// What a subscription event changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// A device, stream, or the defaults.
    Mixer,
    /// A sound card (its profile).
    Card,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = match self.inner {
            SubscriptionInner::PipeWire(_) => "PipeWire",
            SubscriptionInner::Pulse(_) => "Pulse",
            SubscriptionInner::Alsa(_) => "Alsa",
        };
        f.debug_struct("Subscription")
            .field("backend", &backend)
            .finish_non_exhaustive()
    }
}

impl Subscription {
    /// Device and default changes: what the shell shows.
    pub fn connect() -> io::Result<Self> {
        if crate::pipewire::is_available()
            && let Ok(pw) =
                crate::pipewire::PwSubscription::connect(crate::pipewire::MixerDetail::Summary)
        {
            return Ok(Self {
                inner: SubscriptionInner::PipeWire(Box::new(pw)),
            });
        }
        Self::with_mask(
            SUBSCRIPTION_MASK_SINK | SUBSCRIPTION_MASK_SOURCE | SUBSCRIPTION_MASK_SERVER,
        )
        .or_else(|_| Self::connect_alsa())
    }

    /// Also app streams, recordings, and cards: what the Sound page shows.
    pub fn connect_detailed() -> io::Result<Self> {
        if crate::pipewire::is_available()
            && let Ok(pw) =
                crate::pipewire::PwSubscription::connect(crate::pipewire::MixerDetail::Full)
        {
            return Ok(Self {
                inner: SubscriptionInner::PipeWire(Box::new(pw)),
            });
        }
        Self::with_mask(
            SUBSCRIPTION_MASK_SINK
                | SUBSCRIPTION_MASK_SOURCE
                | SUBSCRIPTION_MASK_SERVER
                | SUBSCRIPTION_MASK_SINK_INPUT
                | SUBSCRIPTION_MASK_SOURCE_OUTPUT
                | SUBSCRIPTION_MASK_CARD,
        )
        .or_else(|_| Self::connect_alsa())
    }

    fn connect_alsa() -> io::Result<Self> {
        let cards = crystal_sys::alsa::cards()?;
        let card = cards
            .iter()
            .find(|c| c.has_playback)
            .or_else(|| cards.first())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no ALSA card"))?;
        Ok(Self {
            inner: SubscriptionInner::Alsa(crystal_sys::alsa::ControlMonitor::open(card.card)?),
        })
    }

    fn with_mask(mask: u32) -> io::Result<Self> {
        let mut client = Client::connect()?;
        let mut request = Tags::command(COMMAND_SUBSCRIBE, client.next_tag());
        request.u32(mask);
        client
            .request_ack(request)
            .map_err(|error| contextual("subscribe", error))?;
        Ok(Self {
            inner: SubscriptionInner::Pulse(client),
        })
    }

    /// Reads one pending packet (the descriptor was readable) and reports
    /// whether it was a change event. An error means the server went away.
    pub fn drain(&mut self) -> io::Result<bool> {
        Ok(self.next_change()?.is_some())
    }

    /// Reads one pending packet and reports what changed, if it was an
    /// event.
    pub fn next_change(&mut self) -> io::Result<Option<Change>> {
        match &mut self.inner {
            SubscriptionInner::PipeWire(pw) => pw.next_change(),
            SubscriptionInner::Alsa(mon) => Ok(mon.drain()?.then_some(Change::Mixer)),
            SubscriptionInner::Pulse(client) => {
                let bytes = read_packet(&mut client.stream)?;
                let mut packet = TagReader::new(bytes);
                if packet.u32()? != COMMAND_SUBSCRIBE_EVENT {
                    return Ok(None);
                }
                packet.u32()?; // tag
                let event = packet.u32().unwrap_or(0);
                Ok(Some(if event & FACILITY_MASK == FACILITY_CARD {
                    Change::Card
                } else {
                    Change::Mixer
                }))
            }
        }
    }
}

/// A microphone level meter: a peak-detect record stream on one source
/// that sends [`METER_RATE`] peaks a second. Register it in the poll set
/// while it runs and call [`Self::read`] when it is readable; drop it to
/// stop recording.
pub struct LevelMeter {
    client: Client,
    channel: u32,
}

impl std::fmt::Debug for LevelMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LevelMeter")
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl LevelMeter {
    pub fn start(source: &str) -> io::Result<Self> {
        let mut client = Client::connect()?;
        let mut request = Tags::command(COMMAND_CREATE_RECORD_STREAM, client.next_tag());
        request.sample_spec(FORMAT_FLOAT32LE, 1, METER_RATE);
        request.channel_map(&[POSITION_MONO]);
        request.u32(INVALID_INDEX);
        request.string(source);
        request.u32(u32::MAX); // maxlength
        request.boolean(false); // corked
        request.u32(4); // fragsize: one peak
        // no_remap, no_remix, fix_format, fix_rate, fix_channels, no_move,
        // variable_rate
        for flag in [false, false, false, false, false, true, false] {
            request.boolean(flag);
        }
        request.boolean(true); // peak_detect
        request.boolean(true); // adjust_latency
        request.proplist(&[("media.name", "Microphone level"), ("media.role", "phone")]);
        request.u32(INVALID_INDEX); // direct_on_input
        request.boolean(false); // early_requests
        request.boolean(false); // dont_inhibit_auto_suspend
        request.boolean(false); // fail_on_suspend
        let mut reply = client
            .request(request)
            .map_err(|error| contextual("create record stream", error))?;
        let channel = reply.u32()?;
        Ok(Self { client, channel })
    }

    /// Reads one pending frame. `Some` carries the newest peak (0–1) when
    /// it was audio; an error means the stream or server went away.
    pub fn read(&mut self) -> io::Result<Option<f32>> {
        let (channel, payload) = read_frame(&mut self.client.stream)?;
        if channel == u32::MAX {
            let mut packet = TagReader::new(payload);
            return if packet.u32()? == COMMAND_RECORD_STREAM_KILLED {
                Err(io::Error::other("the microphone went away"))
            } else {
                Ok(None)
            };
        }
        if channel != self.channel {
            return Ok(None);
        }
        Ok(payload
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes).abs())
            .filter(|peak| peak.is_finite())
            .reduce(f32::max)
            .map(|peak| peak.min(1.0)))
    }
}

impl AsFd for LevelMeter {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.client.stream.as_fd()
    }
}

impl AsFd for Subscription {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match &self.inner {
            SubscriptionInner::PipeWire(pw) => pw.as_fd(),
            SubscriptionInner::Pulse(client) => client.stream.as_fd(),
            SubscriptionInner::Alsa(mon) => mon.as_fd(),
        }
    }
}

struct Client {
    stream: UnixStream,
    tag: u32,
    /// The protocol version both ends speak.
    version: u32,
}

impl Client {
    fn connect() -> io::Result<Self> {
        Self::connect_version(PROTOCOL_VERSION)
    }

    fn connect_version(version: u32) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path()?)?;
        stream.set_read_timeout(Some(Duration::from_millis(120)))?;
        stream.set_write_timeout(Some(Duration::from_millis(120)))?;
        let mut client = Self {
            stream,
            tag: 1,
            version,
        };
        let mut auth = Tags::command(COMMAND_AUTH, client.next_tag());
        auth.u32(version);
        auth.arbitrary(&read_cookie());
        let mut reply = client
            .request_auth(auth)
            .map_err(|error| contextual("authenticate", error))?;
        // The low 16 bits are the version; the high ones are shm flags.
        let server_version = reply.u32()? & 0xffff;
        client.version = version.min(server_version);
        let mut identify = Tags::command(COMMAND_SET_CLIENT_NAME, client.next_tag());
        identify.proplist_string("application.name", CLIENT_NAME);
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

    fn mixer(&mut self, detailed: bool) -> io::Result<Mixer> {
        let (default_sink, default_source) = self.defaults()?;
        let sinks = self.devices(COMMAND_GET_SINK_INFO_LIST)?;
        let sources = self.devices(COMMAND_GET_SOURCE_INFO_LIST)?;
        let (streams, recorders) = if detailed {
            (self.streams()?, self.recorders()?)
        } else {
            Default::default()
        };
        Ok(Mixer {
            sinks,
            sources,
            default_sink,
            default_source,
            streams,
            recorders,
        })
    }

    /// Sink inputs in the protocol-15 layout.
    fn streams(&mut self) -> io::Result<Vec<Stream>> {
        let tag = self.next_tag();
        let mut reply = self
            .request(Tags::command(COMMAND_GET_SINK_INPUT_INFO_LIST, tag))
            .map_err(|error| contextual("list streams", error))?;
        let mut streams = Vec::new();
        while !reply.at_end() {
            let index = reply.u32()?;
            let name = reply.string()?.unwrap_or_default();
            reply.u32()?; // owner module
            reply.u32()?; // client
            reply.u32()?; // sink
            reply.sample_spec()?;
            reply.channel_map()?;
            let volumes = reply.cvolume()?;
            reply.usec()?; // buffer latency
            reply.usec()?; // sink latency
            reply.string()?; // resample method
            reply.string()?; // driver
            let muted = reply.boolean()?;
            let [app] = reply.proplist_values(["application.name"])?;
            if app.as_deref() == Some(CLIENT_NAME) || streams.len() >= MAX_STREAMS {
                continue;
            }
            streams.push(Stream {
                index,
                app: app.unwrap_or(name).chars().take(64).collect(),
                volumes,
                muted,
            });
        }
        Ok(streams)
    }

    /// Names of the apps with a source output, in the protocol-15 layout.
    /// Monitor recordings (of an output) are left out.
    fn recorders(&mut self) -> io::Result<Vec<String>> {
        let tag = self.next_tag();
        let mut reply = self
            .request(Tags::command(COMMAND_GET_SOURCE_OUTPUT_INFO_LIST, tag))
            .map_err(|error| contextual("list recordings", error))?;
        let mut names: Vec<String> = Vec::new();
        while !reply.at_end() {
            reply.u32()?; // index
            let name = reply.string()?.unwrap_or_default();
            reply.u32()?; // owner module
            reply.u32()?; // client
            reply.u32()?; // source
            reply.sample_spec()?;
            reply.channel_map()?;
            reply.usec()?; // buffer latency
            reply.usec()?; // source latency
            reply.string()?; // resample method
            reply.string()?; // driver
            let [app, target] = reply.proplist_values(["application.name", "target.object"])?;
            let monitor = target.is_some_and(|target| target.ends_with(".monitor"));
            let name: String = app.unwrap_or(name).chars().take(64).collect();
            if name == CLIENT_NAME || monitor || names.contains(&name) || names.len() >= MAX_STREAMS
            {
                continue;
            }
            names.push(name);
        }
        Ok(names)
    }

    /// Cards in the protocol-29 layout, keeping those with a choice.
    fn cards(&mut self) -> io::Result<Vec<Card>> {
        let tag = self.next_tag();
        let mut reply = self
            .request(Tags::command(COMMAND_GET_CARD_INFO_LIST, tag))
            .map_err(|error| contextual("list cards", error))?;
        let mut cards = Vec::new();
        while !reply.at_end() {
            let index = reply.u32()?;
            let name = reply.string()?.unwrap_or_default();
            reply.u32()?; // owner module
            reply.string()?; // driver
            let count = reply.u32()? as usize;
            if count > 256 {
                return Err(invalid("too many card profiles"));
            }
            let mut profiles = Vec::new();
            for _ in 0..count {
                let profile = reply.string()?.unwrap_or_default();
                let description = reply.string()?.unwrap_or_default();
                reply.u32()?; // sinks
                reply.u32()?; // sources
                reply.u32()?; // priority
                let available = reply.u32()?;
                // A flag on the wire, not `pa_available_t`: 0 means the
                // profile's jack or device is absent.
                if available != 0 && profiles.len() < MAX_PROFILES {
                    profiles.push((profile, description.chars().take(96).collect()));
                }
            }
            let active = reply.string()?.unwrap_or_default();
            let [description] = reply.proplist_values(["device.description"])?;
            let ports = reply.u32()? as usize;
            if ports > 256 {
                return Err(invalid("too many card ports"));
            }
            for _ in 0..ports {
                reply.string()?; // name
                reply.string()?; // description
                reply.u32()?; // priority
                reply.u32()?; // available
                reply.u8()?; // direction
                reply.proplist()?;
                let port_profiles = reply.u32()? as usize;
                if port_profiles > 256 {
                    return Err(invalid("too many port profiles"));
                }
                for _ in 0..port_profiles {
                    reply.string()?;
                }
                reply.s64()?; // latency offset
            }
            if profiles.len() > 1 && cards.len() < MAX_CARDS {
                cards.push(Card {
                    index,
                    description: description
                        .unwrap_or_else(|| name.clone())
                        .chars()
                        .take(96)
                        .collect(),
                    name,
                    profiles,
                    active,
                });
            }
        }
        Ok(cards)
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
            let positions = reply.channel_map()?;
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
                    positions,
                    muted,
                });
            }
        }
        Ok(devices)
    }

    fn play_sample(&mut self, name: &str) -> io::Result<()> {
        let mut request = Tags::command(COMMAND_PLAY_SAMPLE, self.next_tag());
        request.u32(INVALID_INDEX);
        request.null_string();
        request.u32(NORMAL_VOLUME);
        request.string(name);
        request.empty_proplist();
        self.request_ack(request)
    }

    fn upload_sample(&mut self, name: &str, samples: &[i16]) -> io::Result<()> {
        if samples.is_empty() || samples.len() > MAX_SOUND_SAMPLES {
            return Err(invalid("event sound length out of range"));
        }
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut request = Tags::command(COMMAND_CREATE_UPLOAD_STREAM, self.next_tag());
        request.string(name);
        request.sample_spec(FORMAT_S16LE, 1, SOUND_RATE);
        request.channel_map(&[POSITION_MONO]);
        request.u32(bytes.len() as u32);
        // PipeWire names the cached sample after these properties.
        request.proplist(&[
            ("media.name", name),
            ("event.id", name),
            ("media.role", "event"),
        ]);
        let mut reply = self
            .request(request)
            .map_err(|error| contextual("create upload stream", error))?;
        let channel = reply.u32()?;
        for chunk in bytes.chunks(UPLOAD_CHUNK) {
            write_memblock(&mut self.stream, channel, chunk)?;
        }
        let mut finish = Tags::command(COMMAND_FINISH_UPLOAD_STREAM, self.next_tag());
        finish.u32(channel);
        self.request_ack(finish)
            .map_err(|error| contextual("finish upload", error))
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
        // Unsolicited commands (tag -1) may come first; a bounded number
        // are skipped.
        let (command, tag, mut reply) = (0..8)
            .map(|_| -> io::Result<_> {
                let mut reply = TagReader::new(read_packet(&mut self.stream)?);
                let command = reply.u32()?;
                let tag = reply.u32()?;
                Ok((command, tag, reply))
            })
            .find(|packet| !matches!(packet, Ok((_, u32::MAX, _))))
            .ok_or_else(|| invalid("PulseAudio sent no reply"))??;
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

/// Sends audio for an upload stream on `channel`.
fn write_memblock(stream: &mut UnixStream, channel: u32, data: &[u8]) -> io::Result<()> {
    let mut header = [0u8; 20];
    header[0..4].copy_from_slice(&(data.len() as u32).to_be_bytes());
    header[4..8].copy_from_slice(&channel.to_be_bytes());
    stream.write_all(&header)?;
    stream.write_all(data)
}

fn read_packet(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    match read_frame(stream)? {
        (u32::MAX, payload) => Ok(payload),
        _ => Err(invalid("invalid PulseAudio packet descriptor")),
    }
}

/// Reads one frame: a control packet (channel `u32::MAX`) or inline audio
/// for a stream's channel.
fn read_frame(stream: &mut UnixStream) -> io::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 20];
    stream.read_exact(&mut header)?;
    let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let channel = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    let flags = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let control = channel == u32::MAX;
    // Control packets carry no flags; audio may carry a seek mode, but
    // never shared memory, which this client does not offer.
    if length > MAX_PACKET || (control && flags != 0) || flags & FLAG_SHMDATA != 0 {
        return Err(invalid("invalid PulseAudio packet descriptor"));
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload)?;
    Ok((channel, payload))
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
    fn sample_spec(&mut self, format: u8, channels: u8, rate: u32) {
        self.bytes.extend_from_slice(&[b'a', format, channels]);
        self.bytes.extend_from_slice(&rate.to_be_bytes());
    }
    fn channel_map(&mut self, positions: &[u8]) {
        self.bytes.push(b'm');
        self.bytes.push(positions.len() as u8);
        self.bytes.extend_from_slice(positions);
    }
    fn empty_proplist(&mut self) {
        self.bytes.push(b'P');
        self.null_string();
    }
    fn proplist_string(&mut self, key: &str, value: &str) {
        self.proplist(&[(key, value)]);
    }
    fn proplist(&mut self, entries: &[(&str, &str)]) {
        self.bytes.push(b'P');
        for (key, value) in entries {
            self.string(key);
            self.u32((value.len() + 1) as u32);
            let mut bytes = value.as_bytes().to_vec();
            bytes.push(0);
            self.arbitrary(&bytes);
        }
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
        let bytes = self
            .bytes
            .get(self.offset..)
            .and_then(<[u8]>::first_chunk::<4>)
            .ok_or_else(|| invalid("truncated u32"))?;
        self.offset += 4;
        Ok(u32::from_be_bytes(*bytes))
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
    fn channel_map(&mut self) -> io::Result<Vec<u8>> {
        if self.byte()? != b'm' {
            return Err(invalid("expected channel map"));
        }
        let channels = usize::from(self.byte()?);
        if channels == 0 || channels > 32 || self.offset + channels > self.bytes.len() {
            return Err(invalid("invalid channel map"));
        }
        let positions = self.bytes[self.offset..self.offset + channels].to_vec();
        self.offset += channels;
        Ok(positions)
    }
    fn u8(&mut self) -> io::Result<u8> {
        if self.byte()? != b'B' {
            return Err(invalid("expected u8 tag"));
        }
        self.byte()
    }
    fn s64(&mut self) -> io::Result<i64> {
        if self.byte()? != b'r' {
            return Err(invalid("expected s64 tag"));
        }
        let high = u64::from(self.raw_u32()?);
        Ok((high << 32 | u64::from(self.raw_u32()?)) as i64)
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
        self.proplist_values([]).map(|[]| ())
    }

    /// Reads a property list, keeping the string values of `keys`.
    fn proplist_values<const N: usize>(
        &mut self,
        keys: [&str; N],
    ) -> io::Result<[Option<String>; N]> {
        if self.byte()? != b'P' {
            return Err(invalid("expected property list"));
        }
        let mut values = [const { None }; N];
        for _ in 0..4096 {
            let Some(key) = self.string()? else {
                return Ok(values);
            };
            self.u32()?;
            let start = self.offset + 5;
            self.arbitrary()?;
            for (wanted, value) in keys.iter().zip(values.iter_mut()) {
                if value.is_none() && key == *wanted {
                    let bytes = &self.bytes[start..self.offset];
                    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
                    *value = std::str::from_utf8(bytes).ok().map(str::to_owned);
                }
            }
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
        // The loudest channel, as mixers show it.
        assert_eq!(state.percent(), 100);
    }

    #[test]
    fn volume_changes_keep_the_balance() {
        let half = NORMAL_VOLUME / 2;
        assert_eq!(
            scaled_volumes(&[NORMAL_VOLUME, half], 50),
            [half, NORMAL_VOLUME / 4]
        );
        assert_eq!(scaled_volumes(&[0, 0], 40), [percent_volume(40); 2]);
        let device = |volumes: Vec<u32>| AudioDevice {
            index: 0,
            name: String::new(),
            description: String::new(),
            volumes,
            positions: vec![1, 2],
            muted: false,
        };
        assert_eq!(device(vec![half, half]).balance(), Some(0));
        assert_eq!(device(vec![half, half / 2]).balance(), Some(-50));
        assert_eq!(device(vec![0, half]).balance(), Some(100));
        let moved = balanced_volumes(&[half, half], &[1, 2], 25).unwrap();
        assert_eq!(moved, [half * 3 / 4, half]);
        assert_eq!(device(moved).balance(), Some(25));
        // Mono has no balance.
        assert_eq!(balanced_volumes(&[half], &[0], 25), None);
    }

    #[test]
    fn proplist_values_are_picked_out() {
        let mut tags = Tags::command(COMMAND_REPLY, 1);
        tags.proplist(&[("media.name", "Song"), ("application.name", "Player")]);
        tags.u32(7);
        let mut reader = TagReader::new(tags.bytes);
        reader.u32().unwrap();
        reader.u32().unwrap();
        let [app, missing] = reader
            .proplist_values(["application.name", "device.description"])
            .unwrap();
        assert_eq!((app.as_deref(), missing), (Some("Player"), None));
        assert_eq!(reader.u32().unwrap(), 7);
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
    fn live_detailed_mixer_and_cards() {
        let mixer = Mixer::read_detailed().expect("read the detailed mixer");
        eprintln!("{:#?} {:#?}", mixer.streams, mixer.recorders);
        eprintln!("{:#?}", read_cards().expect("read the cards"));
    }

    #[test]
    #[ignore = "requires a live PulseAudio-compatible session socket"]
    fn live_level_meter_reports_peaks() {
        let mixer = Mixer::read().expect("read the live mixer");
        let source = mixer.source().expect("a microphone");
        let mut meter = LevelMeter::start(&source.name).expect("start the meter");
        let peaks: Vec<_> = (0..50)
            .filter_map(|_| meter.read().ok().flatten())
            .collect();
        eprintln!("{peaks:?}");
        assert!(!peaks.is_empty());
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
