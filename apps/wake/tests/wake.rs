//! The rule that counts wakes, and the model on test sounds.

#[allow(dead_code)]
mod common;

use common::{calcifer_at, model};
use hearth_wake::wake::{Detector, Wakes};

/// The places of the new wakes among these scores.
fn wakes(scores: impl IntoIterator<Item = f32>) -> Vec<usize> {
    let mut wakes = Wakes::default();
    let scores = scores.into_iter().enumerate();
    scores
        .filter_map(|(index, score)| wakes.is_new(score).then_some(index))
        .collect()
}

/// Scores of which only these are at the limit.
fn scores(length: usize, at_limit: &[usize]) -> impl Iterator<Item = f32> {
    (0..length).map(|index| {
        if at_limit.contains(&index) {
            0.5
        } else {
            0.499
        }
    })
}

#[test]
fn a_new_wake_needs_more_than_four_scores_below_the_limit() {
    assert_eq!(wakes(scores(20, &[0, 4])), [0]);
    assert_eq!(wakes(scores(20, &[0, 5])), [0, 5]);
    // The time counts from the last score at the limit, not from the last wake.
    assert_eq!(wakes(scores(20, &[3, 6, 9, 13])), [3]);
    assert_eq!(wakes(scores(20, &[3, 6, 9, 14])), [3, 14]);
}

#[test]
fn the_sound_can_come_in_pieces_of_any_length() {
    let sound = calcifer_at(&[0.5, 2.0, 3.5], 5.0);
    // The model takes steps of 1280 samples.
    for length in [160, 3000] {
        let mut detector = Detector::load(&model()).unwrap();
        let mut heard = Vec::new();
        for (index, piece) in sound.chunks(length).enumerate() {
            if detector.hear(piece).unwrap() {
                heard.push((index * length + piece.len()) as f32 / 16_000.0);
            }
        }
        assert_eq!(heard.len(), 3, "{length}: {heard:?}");
        // The word takes 0.65 s.
        for (time, start) in heard.iter().zip([0.5, 2.0, 3.5]) {
            let delay = time - start;
            assert!((0.5..1.3).contains(&delay), "{length}: {heard:?}");
        }
    }
}

#[test]
fn a_restart_forgets_the_sound() {
    let word = calcifer_at(&[0.0], 1.2);
    let (start, end) = word.split_at(6_400);
    let mut detector = Detector::load(&model()).unwrap();

    detector.hear(start).unwrap();
    detector.restart().unwrap();
    assert!(!detector.hear(end).unwrap());

    detector.restart().unwrap();
    assert!(detector.hear(&word).unwrap());
}
