//! The wake word: the model and the rule that counts wakes.

use std::path::Path;

use livekit_wakeword::{FRAME_SAMPLES, WakeWordError, WakeWordModel};

/// The model takes 16-bit mono sound of this rate.
pub const SAMPLE_RATE: u32 = livekit_wakeword::SAMPLE_RATE as u32;

/// The training moves the limit of each model to 0.5. This lower one hears more words
/// that a sentence follows.
const LIMIT: f32 = 0.4;
/// 0.32 seconds of scores, one for each 80 ms.
const PAUSE: u64 = 4;

/// Finds the word in a stream of sound.
pub struct Detector {
    model: WakeWordModel,
    /// Sound that does not fill a step of the model yet.
    rest: Vec<i16>,
    wakes: Wakes,
}

impl Detector {
    pub fn load(model: &Path) -> Result<Self, WakeWordError> {
        Ok(Self {
            model: WakeWordModel::new(&[model], SAMPLE_RATE)?,
            rest: Vec::new(),
            wakes: Wakes::default(),
        })
    }

    /// Hears the next piece of the sound, of any length. Gives true for a new wake.
    pub fn hear(&mut self, piece: &[i16]) -> Result<bool, WakeWordError> {
        self.rest.extend(piece);
        let mut wake = false;
        // The model gives a true score only for a whole step.
        while self.rest.len() >= FRAME_SAMPLES {
            let step: Vec<i16> = self.rest.drain(..FRAME_SAMPLES).collect();
            for score in self.model.predict(&step)?.into_values() {
                wake |= self.wakes.is_new(score);
            }
        }
        Ok(wake)
    }

    /// Forgets the sound, before the sound of another microphone.
    pub fn restart(&mut self) -> Result<(), WakeWordError> {
        self.rest.clear();
        self.model.reset()
    }
}

/// Counts a word once: a new wake needs 0.32 seconds of scores below the limit.
pub struct Wakes {
    /// Scores from the last one at the limit to this one.
    gap: u64,
}

impl Default for Wakes {
    /// The first score at the limit is a wake.
    fn default() -> Self {
        Self { gap: PAUSE }
    }
}

impl Wakes {
    /// Takes the next score. Gives true for a new wake.
    pub fn is_new(&mut self, score: f32) -> bool {
        self.gap += 1;
        if score < LIMIT {
            return false;
        }
        let gap = std::mem::take(&mut self.gap);
        gap > PAUSE
    }
}
