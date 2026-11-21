//! Crystal's event sounds: the notification alert (Refract › Sound ›
//! Alert sound) and the volume feedback tick. They are synthesized here,
//! so no audio files ship, and uploaded once to the audio server's sample
//! cache ([`pulse::play_sound`]). Nothing stays resident in the client.
use crate::pulse::{self, SOUND_RATE};
use std::f32::consts::TAU;
use std::io;

/// The notification alert chosen in Refract (`alert_sound` preference).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
    Crystal,
    Chime,
    Pop,
    None,
}

impl Alert {
    /// Choices as `(preference value, label)`, in Refract's order.
    pub const CHOICES: [(&'static str, &'static str); 4] = [
        ("crystal", "Crystal"),
        ("chime", "Chime"),
        ("pop", "Pop"),
        ("none", "None"),
    ];

    pub fn from_preference(value: &str) -> Self {
        match value {
            "chime" => Self::Chime,
            "pop" => Self::Pop,
            "none" => Self::None,
            _ => Self::Crystal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Crystal => "Crystal",
            Self::Chime => "Chime",
            Self::Pop => "Pop",
            Self::None => "None",
        }
    }

    /// Plays the alert on the default output. `None` plays nothing.
    pub fn play(self) -> io::Result<()> {
        match self {
            Self::Crystal => pulse::play_sound("crystal-alert-crystal-1", crystal),
            Self::Chime => pulse::play_sound("crystal-alert-chime-1", chime),
            Self::Pop => pulse::play_sound("crystal-alert-pop-1", pop),
            Self::None => Ok(()),
        }
    }
}

/// The short tick played after a volume change, at the new level.
pub fn play_feedback() -> io::Result<()> {
    pulse::play_sound("crystal-volume-feedback-1", feedback)
}

/// Peak level of every sound: about −9 dBFS, so alerts never clip.
const PEAK: f32 = 0.35;

/// Two glassy partials with a slight detune, ringing out over 450 ms.
fn crystal() -> Vec<i16> {
    let mut out = silence(0.45);
    bell(
        &mut out,
        0.0,
        &[(1568.0, 1.0), (2352.0, 0.45), (3145.0, 0.2)],
        0.12,
    );
    finish(out)
}

/// A rising two-note chime (E6, then B6).
fn chime() -> Vec<i16> {
    let mut out = silence(0.5);
    bell(&mut out, 0.0, &[(1318.5, 1.0), (2637.0, 0.25)], 0.1);
    bell(&mut out, 0.12, &[(1975.5, 0.9), (3951.0, 0.2)], 0.12);
    finish(out)
}

/// A short upward sweep.
fn pop() -> Vec<i16> {
    let mut out = silence(0.12);
    sweep(&mut out, 420.0, 920.0, 0.05, 0.03);
    finish(out)
}

/// A soft 60 ms tick.
fn feedback() -> Vec<i16> {
    let mut out = silence(0.06);
    bell(&mut out, 0.0, &[(1050.0, 1.0), (2100.0, 0.2)], 0.014);
    finish(out)
}

fn silence(seconds: f32) -> Vec<f32> {
    vec![0.0; (seconds * SOUND_RATE as f32) as usize]
}

/// Linear 3 ms attack, then exponential decay with time constant `tau`.
fn envelope(t: f32, tau: f32) -> f32 {
    let attack = 0.003;
    if t < attack {
        t / attack
    } else {
        (-(t - attack) / tau).exp()
    }
}

/// Adds sine `partials` (frequency, amplitude) starting at `start` seconds.
fn bell(out: &mut [f32], start: f32, partials: &[(f32, f32)], tau: f32) {
    let first = (start * SOUND_RATE as f32) as usize;
    for (i, sample) in out.iter_mut().enumerate().skip(first) {
        let t = (i - first) as f32 / SOUND_RATE as f32;
        let level = envelope(t, tau);
        *sample += partials
            .iter()
            .map(|&(frequency, amplitude)| amplitude * (TAU * frequency * t).sin())
            .sum::<f32>()
            * level;
    }
}

/// Adds a sine gliding from `from` to `to` Hz over `glide` seconds.
fn sweep(out: &mut [f32], from: f32, to: f32, glide: f32, tau: f32) {
    let mut phase = 0.0f32;
    for (i, sample) in out.iter_mut().enumerate() {
        let t = i as f32 / SOUND_RATE as f32;
        let frequency = from + (to - from) * (t / glide).min(1.0);
        phase = (phase + TAU * frequency / SOUND_RATE as f32) % TAU;
        *sample += phase.sin() * envelope(t, tau);
    }
}

/// Normalizes to [`PEAK`], fades the last 5 ms, and converts to S16.
fn finish(mut out: Vec<f32>) -> Vec<i16> {
    let peak = out.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
    let scale = if peak > 0.0 { PEAK / peak } else { 0.0 };
    let fade = (SOUND_RATE as usize / 200).min(out.len());
    let len = out.len();
    for (i, sample) in out.iter_mut().enumerate() {
        let tail = (len - i).min(fade) as f32 / fade.max(1) as f32;
        *sample *= scale * tail;
    }
    out.into_iter()
        .map(|s| (s * f32::from(i16::MAX)) as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_are_short_bounded_and_silent_at_the_end() {
        for samples in [crystal(), chime(), pop(), feedback()] {
            assert!(!samples.is_empty() && samples.len() <= pulse::MAX_SOUND_SAMPLES);
            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
            let limit = (PEAK * f32::from(i16::MAX)) as u16 + 1;
            assert!(peak > limit / 2 && peak <= limit, "peak {peak}");
            assert_eq!(*samples.last().unwrap(), 0);
        }
    }

    #[test]
    fn alert_preferences_round_trip() {
        for (value, label) in Alert::CHOICES {
            assert_eq!(Alert::from_preference(value).label(), label);
        }
        assert_eq!(Alert::from_preference("bogus"), Alert::Crystal);
    }

    #[test]
    #[ignore = "plays sounds on the live session's default output"]
    fn live_sounds_play() {
        for alert in [Alert::Crystal, Alert::Chime, Alert::Pop] {
            alert.play().expect("play alert");
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        play_feedback().expect("play feedback");
    }
}
