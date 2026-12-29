//! The speech code without the program.

#[allow(dead_code)]
mod common;

use std::f32::consts::TAU;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

use common::{WORDS, assert_words, kept, model, read_wav, test_clip, to_48_khz_stereo, words};
use hearth_talk::clips;
use hearth_talk::microphone::convert;
use hearth_talk::speech::Recognizer;

fn tone(hertz: f32, sample_rate: f32) -> impl Iterator<Item = f32> {
    (0..).map(move |index| (index as f32 * hertz / sample_rate * TAU).sin() * 0.5)
}

fn loudest(sound: &[f32]) -> f32 {
    sound
        .iter()
        .fold(0.0, |loudest, part| part.abs().max(loudest))
}

#[test]
fn a_recording_becomes_16_khz_mono() {
    // Only the left side has sound.
    let sound = tone(440.0, 48_000.0).take(48_000);
    let sound: Vec<f32> = sound.flat_map(|sample| [sample, 0.0]).collect();

    let clip = convert(&sound, 2, 48_000);

    assert_eq!(clip.len(), 16_000);
    // The conversion fades at both ends.
    let middle = 100..15_900;
    let expected: Vec<f32> = tone(440.0, 16_000.0).take(16_000).collect();
    for (part, expected) in clip[middle.clone()].iter().zip(&expected[middle]) {
        assert!((part - expected / 2.0).abs() < 0.01, "{part} {expected}");
    }
}

#[test]
fn sound_above_the_new_range_is_removed() {
    // Without a filter, this becomes a tone of 6 kHz.
    let sound: Vec<f32> = tone(10_000.0, 48_000.0).take(48_000).collect();

    let clip = convert(&sound, 1, 48_000);

    assert!(loudest(&clip[100..15_900]) < 0.02);
}

#[test]
fn a_recording_without_sound_stays_empty() {
    assert!(convert(&[], 2, 48_000).is_empty());
}

#[test]
fn clips_are_kept_as_wav_and_text() {
    let folder = tempfile::tempdir().unwrap();
    let speech = folder.path().join("data/speech");

    clips::save(&speech, &[0.0, 0.5, -0.5], "first").unwrap();
    let first = kept(folder.path());
    let bytes = fs::read(&first[1]).unwrap();
    // The name of a clip is its time in milliseconds.
    thread::sleep(Duration::from_millis(2));
    clips::save(&speech, &[0.25], "second").unwrap();

    let files = kept(folder.path());
    let endings: Vec<_> = files.iter().map(|file| file.extension().unwrap()).collect();
    assert_eq!(endings, ["txt", "wav", "txt", "wav"]);
    assert_eq!(files[0].with_extension("wav"), files[1]);
    assert_eq!(files[..2], first);
    assert_eq!(fs::read_to_string(&files[0]).unwrap(), "first");
    assert_eq!(fs::read(&files[1]).unwrap(), bytes);
    assert_eq!(fs::read_to_string(&files[2]).unwrap(), "second");
    for (part, expected) in read_wav(&files[1]).iter().zip([0.0, 0.5, -0.5]) {
        assert!((part - expected).abs() < 0.001, "{part} {expected}");
    }
    assert_eq!(read_wav(&files[1]).len(), 3);
}

#[test]
fn a_clip_that_cannot_be_written_is_an_error() {
    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o500)).unwrap();

    let error = clips::save(folder.path(), &[0.5], "text").unwrap_err();

    assert!(error.to_string().contains("cannot write"), "{error}");
}

#[test]
fn a_missing_model_is_an_error() {
    let error = Recognizer::load(Path::new("no/model")).err().unwrap();

    assert!(
        error.to_string().contains("speech model in no/model"),
        "{error}"
    );
}

/// Also without a network: `unshare -rn` runs this test alone.
#[test]
#[ignore = "needs the speech model"]
fn a_recorded_sentence_becomes_its_text() {
    let folder = tempfile::tempdir().unwrap();
    let original = test_clip();

    let clip = convert(&to_48_khz_stereo(&original), 2, 48_000);
    let text = Recognizer::load(&model()).unwrap().text(&clip);
    clips::save(&folder.path().join("data/speech"), &clip, &text).unwrap();

    assert_words(&text);
    let files = kept(folder.path());
    assert_eq!(fs::read_to_string(&files[0]).unwrap(), text);
    assert!(read_wav(&files[1]).len().abs_diff(original.len()) <= 1);
}

#[test]
#[ignore = "needs the speech model"]
fn silence_has_no_words() {
    let recognizer = Recognizer::load(&model()).unwrap();

    // Two quick presses of Enter give almost nothing.
    for samples in [0, 1, 160, 1_600, 4_000, 8_000, 16_000, 32_000] {
        let text = recognizer.text(&vec![0.0; samples]);
        assert_eq!(text, "", "{samples} samples");
    }
}

#[test]
#[ignore = "needs the speech model"]
fn a_single_short_word_is_heard() {
    // Half a second: "eyes", before a pause.
    let clip = &test_clip()[65_600..73_600];

    let text = Recognizer::load(&model()).unwrap().text(clip);

    assert_eq!(text.to_lowercase().trim_end_matches(['.', ',']), "eyes");
}

#[test]
#[ignore = "needs the speech model"]
fn a_recording_of_many_minutes_is_heard() {
    // 7 minutes and 4 seconds, with 7 cuts.
    let clip = test_clip().repeat(57);

    let text = Recognizer::load(&model()).unwrap().text(&clip);

    assert_eq!(words(&text), [WORDS; 57].join(" "));
}

#[test]
#[ignore = "needs the speech model"]
fn a_sentence_across_the_limit_is_heard() {
    // The first minute ends 1.6 s after the start of the sentence.
    let mut clip = vec![0.0; 58 * 16_000 + 6_400];
    clip.extend(test_clip());

    assert_words(&Recognizer::load(&model()).unwrap().text(&clip));
}
