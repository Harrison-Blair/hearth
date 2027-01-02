//! The test sounds, and a microphone and speakers that need no hardware.

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::stat::Mode;
use nix::unistd::mkfifo;

/// Samples of 16 kHz in 20 ms.
const PIECE: usize = 320;

pub fn model() -> PathBuf {
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/calcifer.onnx");
    assert!(model.exists(), "the tests need {}", model.display());
    model
}

/// The sound of a word, from eSpeak NG: 16 kHz mono.
pub fn word(word: &str) -> Vec<i16> {
    let sounds = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sounds");
    let bytes = fs::read(sounds.join(word).with_extension("wav")).unwrap();
    let samples = bytes[44..].as_chunks().0.iter();
    samples.map(|&sample| i16::from_le_bytes(sample)).collect()
}

/// A sound with "calcifer" at each of these seconds, of this length.
pub fn calcifer_at(starts: &[f32], seconds: f32) -> Vec<i16> {
    let mut sound = vec![0; (seconds * 16_000.0) as usize];
    for start in starts {
        let start = (start * 16_000.0) as usize;
        let word = word("calcifer");
        sound[start..start + word.len()].copy_from_slice(&word);
    }
    sound
}

/// The default devices of a system in a folder.
pub struct Devices {
    folder: PathBuf,
}

impl Devices {
    /// The microphone hears this sound at its real speed, and then silence. Each time
    /// that a program opens the speakers, they write their sound to a new file.
    pub fn new(folder: &Path, sound: Vec<i16>) -> Self {
        let speakers = format!(
            "{{ type file, slave.pcm {{ type null }}, file '{}', format raw, truncate false }}",
            folder.join("speakers").display()
        );
        Self::with_speakers(folder, sound, &speakers)
    }

    pub fn without_speakers(folder: &Path, sound: Vec<i16>) -> Self {
        Self::with_speakers(folder, sound, "missing")
    }

    fn with_speakers(folder: &Path, sound: Vec<i16>, speakers: &str) -> Self {
        let pipe = folder.join("microphone");
        mkfifo(&pipe, Mode::S_IRWXU).unwrap();
        let configuration = format!(
            "pcm.!default {{ type asym, playback.pcm {speakers}, capture.pcm {{ type file, \
             slave.pcm {{ type null }}, file /dev/null, infile '{}', format raw }} }}\n",
            pipe.display()
        );
        fs::write(folder.join("alsa.conf"), configuration).unwrap();
        thread::spawn(move || speak(&pipe, &sound));
        Self {
            folder: folder.into(),
        }
    }

    /// Prepares the program to run in the folder, with the model and these devices. It
    /// cannot reach the sound server and the real devices.
    pub fn command(&self) -> Command {
        let models = self.folder.join("models");
        fs::create_dir(&models).unwrap();
        symlink(model(), models.join("calcifer.onnx")).unwrap();
        command(&self.folder)
    }

    /// The sound of each time that a program opened the speakers, in order.
    pub fn played(&self) -> Vec<Vec<f32>> {
        let files = fs::read_dir(&self.folder).unwrap();
        let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        files.retain(|file| file.file_stem().unwrap() == "speakers");
        files.sort();
        files.iter().map(|file| read_f32(file)).collect()
    }
}

/// Writes the sound in real time to the program that opens the microphone.
fn speak(pipe: &Path, sound: &[i16]) {
    // Waits here until a program opens it.
    let mut pipe = File::options().write(true).open(pipe).unwrap();
    let start = Instant::now();
    let mut pieces = sound.chunks(PIECE).map(<[_]>::to_vec);
    for index in 0.. {
        let piece = pieces.next().unwrap_or(vec![0; PIECE]);
        let bytes: Vec<u8> = piece.into_iter().flat_map(i16::to_le_bytes).collect();
        if let Err(error) = pipe.write_all(&bytes) {
            assert_eq!(error.kind(), ErrorKind::BrokenPipe);
            return;
        }
        let next = start + Duration::from_millis(20) * (index + 1);
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}

/// The program in a folder, without a sound server. ALSA reads `alsa.conf`.
pub fn command(folder: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hearth-wake"));
    command
        .current_dir(folder)
        .env_clear()
        .env("ALSA_CONFIG_PATH", folder.join("alsa.conf"));
    command
}

fn read_f32(file: &Path) -> Vec<f32> {
    let bytes = fs::read(file).unwrap();
    let samples = bytes.as_chunks().0.iter();
    samples.map(|&sample| f32::from_le_bytes(sample)).collect()
}
