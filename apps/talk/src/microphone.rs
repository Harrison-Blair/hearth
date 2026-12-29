//! The default microphone of the system.

use std::sync::mpsc::{self, Receiver};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, ErrorKind, Stream, StreamConfig};
use sherpa_onnx::LinearResampler;
use thiserror::Error;

use crate::speech::SAMPLE_RATE;

#[derive(Debug, Error)]
#[error("cannot use the microphone: {0}")]
pub struct MicrophoneError(#[from] cpal::Error);

pub struct Microphone {
    device: Device,
    config: StreamConfig,
}

impl Microphone {
    /// Finds the microphone. This does not record.
    pub fn find() -> Result<Self, MicrophoneError> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or(cpal::Error::new(ErrorKind::DeviceNotAvailable))?;
        let mut config = device.default_input_config()?.config();
        // Pieces of 20 ms. By default, a sound server can start 2 s late and lose the end.
        config.buffer_size = BufferSize::Fixed(config.sample_rate / 50);
        Ok(Self { device, config })
    }

    pub fn record(&self) -> Result<Recording, MicrophoneError> {
        let (sender, pieces) = mpsc::channel();
        let errors = sender.clone();
        // A send fails only after the end of the recording.
        let stream = self.device.build_input_stream(
            self.config,
            move |piece: &[f32], _: &_| {
                let _ = sender.send(Ok(piece.to_vec()));
            },
            move |error| {
                // After an overrun, the recording goes on.
                if error.kind() != ErrorKind::Xrun {
                    let _ = errors.send(Err(error));
                }
            },
            None,
        )?;
        stream.play()?;
        Ok(Recording {
            stream,
            pieces,
            config: self.config,
        })
    }
}

/// A recording in progress. A drop ends it too.
pub struct Recording {
    stream: Stream,
    pieces: Receiver<Result<Vec<f32>, cpal::Error>>,
    config: StreamConfig,
}

impl Recording {
    /// Ends the recording and gives it as [`SAMPLE_RATE`] mono sound.
    pub fn stop(self) -> Result<Vec<f32>, MicrophoneError> {
        drop(self.stream);
        let pieces = self.pieces.try_iter().collect::<Result<Vec<_>, _>>()?;
        let StreamConfig {
            channels,
            sample_rate,
            ..
        } = self.config;
        Ok(convert(&pieces.concat(), channels, sample_rate))
    }
}

/// Converts interleaved sound to [`SAMPLE_RATE`] mono.
pub fn convert(sound: &[f32], channels: u16, sample_rate: u32) -> Vec<f32> {
    let frames = sound.chunks_exact(channels.into());
    let mono: Vec<f32> = frames
        .map(|frame| frame.iter().sum::<f32>() / f32::from(channels))
        .collect();
    LinearResampler::create(sample_rate as i32, SAMPLE_RATE as i32)
        .expect("both rates are positive")
        .resample(&mono, true)
}
