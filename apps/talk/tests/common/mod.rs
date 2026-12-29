//! The model, its test clip and a microphone that needs no hardware.

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use nix::sys::stat::Mode;
use nix::unistd::mkfifo;
use tokio::process::Command;

const MODEL: &str = "data/models/sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-non-streaming";
/// The words of the test clip of the model, from "The House of the Seven Gables".
pub const WORDS: &str = "well i don't wish to see it any more observed phoebe turning away her eyes \
    it is certainly very like the old portrait";

pub fn model() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // Also for the tests of the workspace, which are not in apps/.
    let root = root.ancestors().find(|root| root.join(MODEL).exists());
    root.expect("AGENTS.md has the command that downloads the model")
        .join(MODEL)
}

/// The text without capitals and punctuation.
pub fn words(text: &str) -> String {
    text.to_lowercase().replace([',', '.', '"', '”', '“'], "")
}

/// The text has the words of the test clip, with any capitals and punctuation.
pub fn assert_words(text: &str) {
    assert_eq!(words(text), WORDS, "{text:?}");
}

/// Reads a 16 kHz mono WAV file of 16-bit samples, and checks that it is one.
pub fn read_wav(path: &Path) -> Vec<f32> {
    let bytes = fs::read(path).unwrap();
    let (header, sound) = bytes.split_at(44);
    assert_eq!(
        (&header[..4], &header[8..16]),
        (&b"RIFF"[..], &b"WAVEfmt "[..])
    );
    // PCM, 1 channel, 16000 samples and 32000 bytes in a second, 2 bytes and 16 bits
    // in a sample.
    let format = [1, 0, 1, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0];
    assert_eq!(header[20..36], format);
    assert_eq!(&header[36..40], b"data");
    assert_eq!(
        header[40..],
        u32::try_from(sound.len()).unwrap().to_le_bytes()
    );
    let samples = sound.as_chunks().0.iter();
    samples
        .map(|&sample| f32::from(i16::from_le_bytes(sample)) / 32768.0)
        .collect()
}

pub fn test_clip() -> Vec<f32> {
    read_wav(&model().join("test_wavs/0.wav"))
}

/// Converts 16 kHz mono to 48 kHz stereo, the usual format of a microphone.
pub fn to_48_khz_stereo(clip: &[f32]) -> Vec<f32> {
    let pairs = clip.windows(2);
    pairs
        .flat_map(|pair| [0.0, 1.0, 2.0].map(|third| pair[0] + (pair[1] - pair[0]) * third / 3.0))
        .flat_map(|sample| [sample, sample])
        .collect()
}

/// A default microphone of 48 kHz stereo. Each time a program opens it, it hears the
/// same sound from the start and then silence.
pub struct Microphone {
    configuration: PathBuf,
    heard: Receiver<()>,
}

impl Microphone {
    pub fn new(folder: &Path, sound: &[f32]) -> Self {
        let bytes = sound.iter().flat_map(|part| part.to_le_bytes());
        Self::start(folder, bytes.collect(), "pcm.!default pcm.pipe")
    }

    /// A microphone that takes no format but integers. Its own one has 32 bits.
    pub fn with_integers(folder: &Path, sound: &[f32]) -> Self {
        let integers = sound.iter().map(|part| (part * 2_f32.powi(31)) as i32);
        let device = "pcm.!default { type linear, slave { pcm pipe, format S32_LE } }";
        Self::start(
            folder,
            integers.flat_map(i32::to_le_bytes).collect(),
            device,
        )
    }

    /// All samples have 4 bytes.
    fn start(folder: &Path, mut bytes: Vec<u8>, default: &str) -> Self {
        let pipe = folder.join("microphone");
        mkfifo(&pipe, Mode::S_IRWXU).unwrap();
        let configuration = folder.join("alsa.conf");
        let device = format!(
            "pcm.pipe {{ type file, slave.pcm {{ type null }}, file /dev/null, \
             infile '{}', format raw }}\n{default}\n",
            pipe.display()
        );
        fs::write(&configuration, device).unwrap();

        // More silence than the pipe holds: when it is written, the sound was read.
        let second = 48_000 * 2;
        bytes.resize(bytes.len() + second * 4, 0);
        let (sender, heard) = mpsc::channel();
        thread::spawn(move || {
            // Waits here until a program opens the microphone.
            while let Ok(mut pipe) = File::options().write(true).open(&pipe) {
                let mut result = pipe.write_all(&bytes);
                if result.is_ok() && sender.send(()).is_err() {
                    return;
                }
                while result.is_ok() {
                    thread::sleep(Duration::from_millis(10));
                    result = pipe.write_all(&[0; 3840]);
                }
                assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
            }
        });
        Self {
            configuration,
            heard,
        }
    }

    /// Waits until the program has heard the sound.
    pub fn wait(&self) {
        let limit = Duration::from_secs(20);
        self.heard.recv_timeout(limit).expect("nothing listens");
    }
}

/// Prepares a program to run in this folder. It cannot reach the sound server and the
/// real microphone.
pub fn isolate(command: &mut Command, folder: &Path, configuration: &Path) {
    command
        .current_dir(folder)
        .env_clear()
        .env("ALSA_CONFIG_PATH", configuration)
        .kill_on_drop(true);
}

impl Microphone {
    /// Prepares a program to run in this folder, with the model and this microphone.
    pub fn connect(&self, command: &mut Command, folder: &Path) {
        let link = folder.join(MODEL);
        if !link.exists() {
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(model(), link).unwrap();
        }
        isolate(command, folder, &self.configuration);
    }
}

/// The names of the kept files, in order.
pub fn kept(folder: &Path) -> Vec<PathBuf> {
    let Ok(files) = fs::read_dir(folder.join("data/speech")) else {
        return Vec::new();
    };
    let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
    files.sort();
    files
}
