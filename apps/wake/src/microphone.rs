//! The default microphone of the system.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, ErrorKind, Host, Stream, StreamConfig};
use thiserror::Error;

use crate::wake::SAMPLE_RATE;

/// A microphone gives sound all the time, also in a silent room.
const STALL: Duration = Duration::from_secs(3);

#[derive(Debug, Error)]
pub enum MicrophoneError {
    #[error("there is no microphone")]
    Missing,
    #[error("cannot use the microphone: {0}")]
    Unusable(#[from] cpal::Error),
    #[error("the microphone stopped sending sound")]
    Stalled,
}

#[derive(PartialEq)]
pub struct Microphone(Device);

impl Microphone {
    /// Finds the one that is the default now. This does not open it.
    pub fn find(host: &Host) -> Result<Self, MicrophoneError> {
        host.default_input_device()
            .filter(|device| !is_monitor(device))
            .map(Self)
            .ok_or(MicrophoneError::Missing)
    }

    pub fn name(&self) -> Result<String, MicrophoneError> {
        Ok(self.0.description()?.name().into())
    }

    /// Starts to listen. The system converts the sound to the format of the model.
    pub fn listen(&self) -> Result<Sound, MicrophoneError> {
        // Pieces of 20 ms. By default, a sound server can start 2 s late.
        let config = StreamConfig {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            buffer_size: BufferSize::Fixed(SAMPLE_RATE / 50),
        };
        // Holds one second. If the program is later than that, sound is lost, as in an
        // overrun, and the memory does not grow.
        let (sender, pieces) = mpsc::sync_channel(50);
        let errors = sender.clone();
        let stream = self.0.build_input_stream(
            config,
            move |piece: &[i16], _: &_| {
                let _ = sender.try_send(Ok(piece.to_vec()));
            },
            move |error| {
                // After an overrun, the sound goes on.
                if error.kind() != ErrorKind::Xrun {
                    let _ = errors.try_send(Err(error));
                }
            },
            None,
        )?;
        stream.play()?;
        Ok(Sound {
            _stream: stream,
            pieces,
        })
    }
}

/// Without a microphone, the default of PulseAudio can be the monitor of an output: the
/// sound that the computer plays. PulseAudio and PipeWire end its name like this.
fn is_monitor(device: &Device) -> bool {
    device.id().is_ok_and(|id| id.id().ends_with(".monitor"))
}

/// The sound of a microphone from now on. A drop ends it.
pub struct Sound {
    _stream: Stream,
    pieces: Receiver<Result<Vec<i16>, cpal::Error>>,
}

impl Sound {
    /// Waits for the next piece.
    pub fn next_piece(&self) -> Result<Vec<i16>, MicrophoneError> {
        let piece = self.pieces.recv_timeout(STALL);
        Ok(piece.map_err(|_| MicrophoneError::Stalled)??)
    }
}
