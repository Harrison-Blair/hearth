//! The default microphone of the system.

use std::sync::mpsc::{self, Receiver};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, Device, DeviceId, ErrorKind, FromSample, I24, SampleFormat, SizedSample, Stream,
    StreamConfig,
};
use sherpa_onnx::LinearResampler;
use thiserror::Error;

use crate::speech::SAMPLE_RATE;

#[derive(Debug, Error)]
#[error("cannot use the microphone: {0}")]
pub struct MicrophoneError(#[from] cpal::Error);

pub struct Microphone {
    device: Device,
    format: SampleFormat,
    config: StreamConfig,
}

impl Microphone {
    /// Finds the one that is the default now. This does not record.
    pub fn find() -> Result<Self, MicrophoneError> {
        let device = cpal::default_host()
            .default_input_device()
            .filter(|device| !is_monitor(device))
            .ok_or(cpal::Error::new(ErrorKind::DeviceNotAvailable))?;
        let supported = device.default_input_config()?;
        let mut config = supported.config();
        // Pieces of 20 ms. By default, a sound server can start 2 s late and lose the end.
        config.buffer_size = BufferSize::Fixed(config.sample_rate / 50);
        Ok(Self {
            device,
            format: supported.sample_format(),
            config,
        })
    }

    /// The same for each find of the same microphone.
    pub fn id(&self) -> Result<DeviceId, MicrophoneError> {
        Ok(self.device.id()?)
    }

    /// Records in the format of the microphone, because some take no other.
    pub fn record(&self) -> Result<Recording, MicrophoneError> {
        match self.format {
            SampleFormat::U8 => self.record_as::<u8>(),
            SampleFormat::I16 => self.record_as::<i16>(),
            SampleFormat::I24 => self.record_as::<I24>(),
            SampleFormat::I32 => self.record_as::<i32>(),
            SampleFormat::F32 => self.record_as::<f32>(),
            _ => Err(cpal::Error::new(ErrorKind::UnsupportedConfig).into()),
        }
    }

    fn record_as<T: SizedSample>(&self) -> Result<Recording, MicrophoneError>
    where
        f32: FromSample<T>,
    {
        let (sender, pieces) = mpsc::channel();
        let errors = sender.clone();
        // A send fails only after the end of the recording.
        let stream = self.device.build_input_stream(
            self.config,
            move |piece: &[T], _: &_| {
                let piece = piece.iter().map(|&sample| f32::from_sample_(sample));
                let _ = sender.send(Ok(piece.collect()));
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

/// Without a microphone, the default of PulseAudio can be the monitor of an output: the
/// sound that the computer plays. PulseAudio and PipeWire end its name like this.
fn is_monitor(device: &Device) -> bool {
    device.id().is_ok_and(|id| id.id().ends_with(".monitor"))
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
