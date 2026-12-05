//! Speech output. speech-dispatcher (SSIP over its per-user socket) is
//! preferred: it queues, interrupts, and speaks through the user's chosen
//! voice and audio. When it is missing the reader starts espeak-ng once per
//! utterance instead. Nothing here sleeps or polls: the dispatcher's
//! replies and the children's exits are descriptors in the reader's poll
//! set.

use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::net::UnixStream;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::Child;
use std::time::Duration;

/// Utterances waiting for a synthesizer; older ones are dropped first.
pub const MAX_QUEUED: usize = 32;
/// Bytes handed to espeak-ng at once: below a pipe's buffer, so writing
/// never waits for the synthesizer.
pub const MAX_SYNTH_BYTES: usize = 60 * 1024;
/// A dispatcher that stops reading for this long is treated as gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// A running child and the descriptor that turns readable when it exits.
/// Dropping it kills and reaps the child if it is still running.
struct Watched {
    child: Child,
    exit: OwnedFd,
}

impl Watched {
    fn new(mut child: Child) -> io::Result<Self> {
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exit) => Ok(Self { child, exit }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

enum Backend {
    /// `speech-dispatcher --spawn` is starting the daemon.
    Starting(Watched),
    Dispatcher(UnixStream),
    /// espeak-ng, one child per utterance.
    Synthesizer(Option<Watched>),
    /// Neither is installed: the reader runs, but says nothing.
    Silent,
}

/// Whether an utterance interrupts current speech or queues behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Silence pending speech first (focus moves, commands).
    Interrupt,
    /// Queue behind what is currently spoken (live regions).
    Queue,
}

/// How the reader sounds (Refract › Accessibility).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Voice {
    /// -100 (slowest) to 100 (fastest).
    pub rate: i32,
    pub kind: VoiceKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceKind {
    #[default]
    Default,
    Female,
    Male,
}

impl VoiceKind {
    /// A `crystal_config::READER_VOICE_CHOICES` choice.
    pub fn from_choice(choice: &str) -> Self {
        match choice {
            "Female" => Self::Female,
            "Male" => Self::Male,
            _ => Self::Default,
        }
    }
}

pub struct Speaker {
    backend: Backend,
    queue: VecDeque<String>,
    client_name: String,
    language: Option<String>,
    voice: Voice,
    reported: bool,
}

impl Speaker {
    /// Connects to speech-dispatcher, starting it when it is installed but
    /// not running, or falls back to espeak-ng.
    pub fn new(user: Option<&str>, language: Option<String>, voice: Voice) -> Self {
        let mut speaker = Self {
            backend: Backend::Silent,
            queue: VecDeque::new(),
            client_name: client_name(user),
            language,
            voice,
            reported: false,
        };
        speaker.backend = match speaker.connect() {
            Some(stream) => Backend::Dispatcher(stream),
            None => match crystal_sys::speech::start_dispatcher().and_then(Watched::new) {
                Ok(starter) => Backend::Starting(starter),
                Err(_) => Backend::Synthesizer(None),
            },
        };
        speaker
    }

    fn connect(&self) -> Option<UnixStream> {
        let mut stream = crystal_sys::speech::connect_dispatcher().ok()?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok()?;
        let setup = format!(
            "SET SELF CLIENT_NAME {}\r\nSET SELF PRIORITY MESSAGE\r\n{}",
            self.client_name,
            ssip_voice(self.voice)
        );
        stream.write_all(setup.as_bytes()).ok()?;
        Some(stream)
    }

    /// Changes the rate and voice. The dispatcher takes it at once; espeak-ng
    /// from the next utterance.
    pub fn set_voice(&mut self, voice: Voice) {
        if voice == self.voice {
            return;
        }
        let back_to_default = voice.kind == VoiceKind::Default && self.voice.kind != voice.kind;
        self.voice = voice;
        if let Backend::Dispatcher(stream) = &mut self.backend {
            // SSIP cannot name "the dispatcher's own voice": a new
            // connection starts with it.
            if back_to_default || stream.write_all(ssip_voice(voice).as_bytes()).is_err() {
                self.dispatcher_lost();
            }
        }
    }

    /// Speaks `text`, either interrupting pending speech or queueing behind it.
    pub fn speak(&mut self, text: &str, priority: Priority) {
        let text = one_line(text);
        if text.is_empty() {
            return;
        }
        if priority == Priority::Interrupt {
            self.stop();
        }
        match &mut self.backend {
            Backend::Dispatcher(stream) => {
                if stream.write_all(ssip_speak(&text).as_bytes()).is_err() {
                    self.dispatcher_lost();
                    self.enqueue(text);
                    self.pump();
                }
            }
            Backend::Starting(_) | Backend::Synthesizer(_) => {
                self.enqueue(text);
                self.pump();
            }
            Backend::Silent => {
                // Try again: the dispatcher may have been installed or
                // started since.
                if let Some(mut stream) = self.connect()
                    && stream.write_all(ssip_speak(&text).as_bytes()).is_ok()
                {
                    self.backend = Backend::Dispatcher(stream);
                }
            }
        }
    }

    /// Silences speech now and drops everything queued.
    pub fn stop(&mut self) {
        self.queue.clear();
        match &mut self.backend {
            Backend::Dispatcher(stream) => {
                if stream.write_all(b"CANCEL SELF\r\n").is_err() {
                    self.dispatcher_lost();
                }
            }
            Backend::Synthesizer(current) => {
                if let Some(child) = current.take() {
                    child.kill();
                }
            }
            Backend::Starting(_) | Backend::Silent => {}
        }
    }

    fn enqueue(&mut self, text: String) {
        if self.queue.len() >= MAX_QUEUED {
            self.queue.pop_front();
        }
        self.queue.push_back(text);
    }

    /// The dispatcher went away: reconnect once, else fall back.
    fn dispatcher_lost(&mut self) {
        self.backend = match self.connect() {
            Some(stream) => Backend::Dispatcher(stream),
            None => Backend::Synthesizer(None),
        };
    }

    /// Starts the next queued utterance on an idle synthesizer, or hands
    /// the queue to a dispatcher that just connected.
    fn pump(&mut self) {
        match &mut self.backend {
            Backend::Dispatcher(stream) => {
                let mut failed = false;
                while let Some(text) = self.queue.pop_front() {
                    if stream.write_all(ssip_speak(&text).as_bytes()).is_err() {
                        self.queue.push_front(text);
                        failed = true;
                        break;
                    }
                }
                if failed {
                    self.backend = Backend::Synthesizer(None);
                    self.pump();
                }
            }
            Backend::Synthesizer(current) => {
                if current.is_some() {
                    return;
                }
                let Some(text) = self.queue.pop_front() else {
                    return;
                };
                let voice = synthesizer_voice(self.language.as_deref(), self.voice.kind);
                match crystal_sys::speech::start_synthesizer(self.voice.rate, voice.as_deref()) {
                    Ok(mut child) => {
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(clip(&text, MAX_SYNTH_BYTES).as_bytes());
                            let _ = stdin.write_all(b"\n");
                        }
                        match Watched::new(child) {
                            Ok(watched) => *current = Some(watched),
                            Err(_) => self.backend = Backend::Silent,
                        }
                    }
                    Err(error) => {
                        if !self.reported {
                            self.reported = true;
                            eprintln!(
                                "crystal-reader: no speech: install speech-dispatcher or \
                                 espeak-ng ({error})"
                            );
                        }
                        self.queue.clear();
                        self.backend = Backend::Silent;
                    }
                }
            }
            Backend::Starting(_) | Backend::Silent => {}
        }
    }

    /// Descriptors for the reader's poll set.
    pub fn poll_fd(&self) -> Option<BorrowedFd<'_>> {
        match &self.backend {
            Backend::Starting(starter) => Some(starter.exit.as_fd()),
            Backend::Dispatcher(stream) => Some(stream.as_fd()),
            Backend::Synthesizer(Some(child)) => Some(child.exit.as_fd()),
            Backend::Synthesizer(None) | Backend::Silent => None,
        }
    }

    /// The descriptor from [`Self::poll_fd`] is ready.
    pub fn ready(&mut self) {
        match &mut self.backend {
            Backend::Starting(starter) => {
                if !starter.exited() {
                    return;
                }
                self.backend = match self.connect() {
                    Some(stream) => Backend::Dispatcher(stream),
                    None => Backend::Synthesizer(None),
                };
                self.pump();
            }
            Backend::Dispatcher(stream) => {
                // Replies are status lines the reader does not need; read
                // what is there (the socket is readable, so this returns).
                let mut buffer = [0u8; 1024];
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => self.dispatcher_lost(),
                    Ok(_) => {}
                }
            }
            Backend::Synthesizer(current) => {
                if current.as_mut().is_some_and(Watched::exited) {
                    *current = None;
                    self.pump();
                }
            }
            Backend::Silent => {}
        }
    }
}

/// SSIP commands for `voice`: the rate always, the voice type unless it is
/// the default (the dispatcher's own choice).
fn ssip_voice(voice: Voice) -> String {
    let rate = voice.rate.clamp(-100, 100);
    match voice.kind {
        VoiceKind::Default => format!("SET SELF RATE {rate}\r\n"),
        VoiceKind::Female => format!("SET SELF RATE {rate}\r\nSET SELF VOICE_TYPE FEMALE1\r\n"),
        VoiceKind::Male => format!("SET SELF RATE {rate}\r\nSET SELF VOICE_TYPE MALE1\r\n"),
    }
}

/// The espeak-ng voice: the locale's language with a variant for a
/// female or male voice (`en-gb+f3`).
fn synthesizer_voice(language: Option<&str>, kind: VoiceKind) -> Option<String> {
    let variant = match kind {
        VoiceKind::Default => return language.map(str::to_owned),
        VoiceKind::Female => "f3",
        VoiceKind::Male => "m3",
    };
    Some(format!("{}+{variant}", language.unwrap_or("en")))
}

/// `user:crystal-reader:main`, with only safe characters in the user part.
fn client_name(user: Option<&str>) -> String {
    let user: String = user
        .unwrap_or("user")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(32)
        .collect();
    let user = if user.is_empty() { "user".into() } else { user };
    format!("{user}:crystal-reader:main")
}

/// One SSIP `SPEAK` exchange, pipelined: the dispatcher reads the data
/// lines after its `230` reply. A line starting with a dot is escaped by
/// doubling it, so text never ends the data early.
fn ssip_speak(text: &str) -> String {
    let mut message = String::with_capacity(text.len() + 16);
    message.push_str("SPEAK\r\n");
    if text.starts_with('.') {
        message.push('.');
    }
    message.push_str(text);
    message.push_str("\r\n.\r\n");
    message
}

/// Text as one line without controls: SSIP data is line-based.
fn one_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            if !line.ends_with(' ') {
                line.push(' ');
            }
        } else {
            line.push(c);
        }
    }
    line.trim().to_owned()
}

fn clip(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssip_text_cannot_end_the_data_or_add_commands() {
        assert_eq!(ssip_speak("Hello"), "SPEAK\r\nHello\r\n.\r\n");
        assert_eq!(ssip_speak("."), "SPEAK\r\n..\r\n.\r\n");
        let text = one_line("a\r\n.\r\nQUIT\r\nb");
        assert!(!text.contains('\n') && !text.contains('\r'));
        assert_eq!(text, "a . QUIT b");
    }

    #[test]
    fn client_names_keep_only_safe_characters() {
        assert_eq!(client_name(Some("ada")), "ada:crystal-reader:main");
        assert_eq!(
            client_name(Some("x:y\r\nQUIT")),
            "xyQUIT:crystal-reader:main"
        );
        assert_eq!(client_name(None), "user:crystal-reader:main");
        assert_eq!(client_name(Some("::")), "user:crystal-reader:main");
    }

    #[test]
    fn clipping_keeps_whole_characters() {
        assert_eq!(clip("héllo", 2), "h");
        assert_eq!(clip("héllo", 3), "hé");
        assert_eq!(clip("hi", 10), "hi");
    }

    #[test]
    fn a_dispatcher_receives_setup_speech_and_cancels() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut speaker = Speaker {
            backend: Backend::Dispatcher(ours),
            queue: VecDeque::new(),
            client_name: client_name(Some("ada")),
            language: None,
            voice: Voice::default(),
            reported: false,
        };
        speaker.speak("Files, button", Priority::Interrupt);
        speaker.set_voice(Voice {
            rate: 40,
            kind: VoiceKind::Female,
        });
        speaker.speak("Saved", Priority::Queue);
        drop(speaker);
        let mut received = String::new();
        theirs.read_to_string(&mut received).unwrap();
        assert_eq!(
            received,
            "CANCEL SELF\r\nSPEAK\r\nFiles, button\r\n.\r\n\
             SET SELF RATE 40\r\nSET SELF VOICE_TYPE FEMALE1\r\n\
             SPEAK\r\nSaved\r\n.\r\n"
        );
    }

    #[test]
    fn synthesizer_voices_add_a_variant_to_the_language() {
        assert_eq!(
            synthesizer_voice(Some("en-gb"), VoiceKind::Default).as_deref(),
            Some("en-gb")
        );
        assert_eq!(synthesizer_voice(None, VoiceKind::Default), None);
        assert_eq!(
            synthesizer_voice(Some("de-de"), VoiceKind::Male).as_deref(),
            Some("de-de+m3")
        );
        assert_eq!(
            synthesizer_voice(None, VoiceKind::Female).as_deref(),
            Some("en+f3")
        );
        assert_eq!(
            ssip_voice(Voice {
                rate: 500,
                kind: VoiceKind::Default
            }),
            "SET SELF RATE 100\r\n"
        );
    }
}
