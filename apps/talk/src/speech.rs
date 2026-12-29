//! English speech to text. It runs on this computer and needs no network.

use std::path::{Path, PathBuf};

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};
use thiserror::Error;

/// Samples in one second of the sound that the model reads.
pub const SAMPLE_RATE: u32 = 16_000;
/// The model invents words in shorter clips without speech, and the library aborts the
/// program for a clip of almost no samples.
const SHORTEST: usize = SAMPLE_RATE as usize * 3 / 2;
/// One minute. Memory and time grow with the square of the length, and the library aborts
/// the program for a clip of more than 6 minutes.
const LONGEST: usize = SAMPLE_RATE as usize * 60;
/// A longer clip is cut in the quietest [`PAUSE`] of the last 10 s before the limit.
const SEARCH: usize = SAMPLE_RATE as usize * 10;
/// A fifth of a second, as between two phrases.
const PAUSE: usize = SAMPLE_RATE as usize / 5;

#[derive(Debug, Error)]
#[error("cannot load the speech model in {}: AGENTS.md has the command that downloads it", .0.display())]
pub struct ModelError(PathBuf);

/// The speech model Parakeet.
pub struct Recognizer(OfflineRecognizer);

impl Recognizer {
    pub fn load(folder: &Path) -> Result<Self, ModelError> {
        let file = |name| Some(folder.join(name).to_string_lossy().into_owned());
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer = OfflineTransducerModelConfig {
            encoder: file("encoder.int8.onnx"),
            decoder: file("decoder.int8.onnx"),
            joiner: file("joiner.int8.onnx"),
        };
        config.model_config.tokens = file("tokens.txt");
        config.model_config.model_type = Some("nemo_transducer".into());
        // More threads are not faster for a sentence.
        config.model_config.num_threads = 4;
        OfflineRecognizer::create(&config)
            .map(Self)
            .ok_or_else(|| ModelError(folder.into()))
    }

    /// The words in a clip of [`SAMPLE_RATE`] mono sound. Without words, this is empty.
    pub fn text(&self, clip: &[f32]) -> String {
        let mut texts = Vec::new();
        let mut rest = clip;
        while !rest.is_empty() {
            let (part, after) = rest.split_at(end_of_part(rest));
            texts.push(self.part(part));
            rest = after;
        }
        texts.retain(|text| !text.is_empty());
        texts.join(" ")
    }

    fn part(&self, part: &[f32]) -> String {
        // Silence on both sides. On one side only, it hides short words such as "yes".
        let missing = SHORTEST.saturating_sub(part.len());
        let mut padded = vec![0.0; missing / 2];
        padded.extend(part);
        padded.resize(part.len() + missing, 0.0);

        let stream = self.0.create_stream();
        stream.accept_waveform(SAMPLE_RATE as i32, &padded);
        self.0.decode(&stream);
        let result = stream.get_result().expect("a decoded stream");
        result.text.trim().into()
    }
}

/// The length of the first part of a clip. A cut inside a word would lose it.
fn end_of_part(clip: &[f32]) -> usize {
    if clip.len() <= LONGEST {
        return clip.len();
    }
    let start = LONGEST - SEARCH;
    let loudness = |place: &usize| -> f32 {
        let sound = &clip[*place..place + PAUSE];
        sound.iter().map(|sample| sample * sample).sum()
    };
    let quietest = (start..LONGEST)
        .step_by(PAUSE)
        .min_by(|one, other| loudness(one).total_cmp(&loudness(other)));
    quietest.expect("the search has places") + PAUSE / 2
}
