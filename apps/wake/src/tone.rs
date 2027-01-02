//! The tone that answers the wake word.

use std::f32::consts::TAU;
use std::sync::mpsc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, ErrorKind, Host, StreamConfig};
use thiserror::Error;

const SAMPLE_RATE: u32 = 48_000;
/// Two short rising notes: hertz, seconds, and the seconds in which the note decays.
const NOTES: [(f32, f32, f32); 2] = [(659.26, 0.12, 0.12), (987.77, 0.28, 0.1)];
const LOUDNESS: f32 = 0.3;
/// The last output can go away while the tone plays. Then the tone has no end.
const STALL: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum ToneError {
    #[error("there are no speakers")]
    NoSpeakers,
    #[error("cannot play the tone: {0}")]
    Unplayable(#[from] cpal::Error),
}

/// The default output of the system.
pub struct Speakers(Device);

impl Speakers {
    /// Finds the output that is the default now.
    pub fn find(host: &Host) -> Result<Self, ToneError> {
        host.default_output_device()
            .filter(|device| !is_silent(device))
            .map(Self)
            .ok_or(ToneError::NoSpeakers)
    }

    /// Plays the tone to its end.
    pub fn play(&self) -> Result<(), ToneError> {
        let config = StreamConfig {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            buffer_size: BufferSize::Fixed(SAMPLE_RATE / 50),
        };
        let (sender, end) = mpsc::channel();
        let errors = sender.clone();
        let mut tone = tone().into_iter();
        let stream = self.0.build_output_stream(
            config,
            move |piece: &mut [f32], _: &_| {
                // The pieces before a silent one are on their way to the speakers.
                if tone.len() == 0 {
                    let _ = sender.send(Ok(()));
                }
                piece.fill_with(|| tone.next().unwrap_or(0.0));
            },
            move |error| {
                if error.kind() != ErrorKind::Xrun {
                    let _ = errors.send(Err(error));
                }
            },
            None,
        )?;
        stream.play()?;
        let end = end.recv_timeout(STALL);
        Ok(end.map_err(|_| ToneError::NoSpeakers)??)
    }
}

/// Without speakers, PipeWire and PulseAudio can play to this output, which has no sound.
fn is_silent(device: &Device) -> bool {
    device.id().is_ok_and(|id| id.id() == "auto_null")
}

fn tone() -> Vec<f32> {
    let tone: Vec<f32> = NOTES.into_iter().flat_map(note).collect();
    let loudest = tone
        .iter()
        .fold(0.0, |loudest: f32, part| loudest.max(part.abs()));
    tone.iter().map(|part| part / loudest * LOUDNESS).collect()
}

fn note((hertz, seconds, decay): (f32, f32, f32)) -> impl Iterator<Item = f32> {
    (0..(seconds * SAMPLE_RATE as f32).round() as u32).map(move |index| {
        let time = index as f32 / SAMPLE_RATE as f32;
        let wave = (TAU * hertz * time).sin() + 0.25 * (TAU * 2.0 * hertz * time).sin();
        // Without the short fades, the start and the end of a note click.
        let fade = (time / 0.005).min((seconds - time) / 0.02).min(1.0);
        wave * (-time / decay).exp() * fade
    })
}
