//! The kept clips: what was said, as sound and as text.

use std::path::Path;
use std::{fs, io};

use chrono::Utc;

use crate::speech::SAMPLE_RATE;

/// Writes a clip of [`SAMPLE_RATE`] mono sound and its text into the folder. Both files
/// have the time as their name.
pub fn save(folder: &Path, clip: &[f32], text: &str) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let name = Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ.wav").to_string();
    let path = folder.join(name);
    if !sherpa_onnx::write(&path.to_string_lossy(), clip, SAMPLE_RATE as i32) {
        let message = format!("cannot write {}", path.display());
        return Err(io::Error::other(message));
    }
    fs::write(path.with_extension("txt"), text)
}
