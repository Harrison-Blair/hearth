use chrono::{DateTime, TimeDelta, Utc};
use hearth_backend::config::HistoryConfig;
use hearth_backend::history::{History, Turn};
use hearth_backend::llm::ChatMessage;

fn now() -> DateTime<Utc> {
    "2025-01-01T12:00:00Z".parse().unwrap()
}

/// A history of 10 minutes with these turns: the text and its age in minutes.
fn history(max_turns: usize, turns: &[(&str, i64)]) -> History {
    let mut history = History::new(&HistoryConfig {
        window_minutes: 10.try_into().unwrap(),
        max_turns: max_turns.try_into().unwrap(),
    });
    for (text, age) in turns {
        let turn = Turn {
            device_id: "A".into(),
            user_text: (*text).into(),
            reply_text: format!("reply to {text}"),
            started_at: now() - TimeDelta::minutes(*age),
        };
        history.add(now(), turn);
    }
    history
}

/// The messages for the text `now` from device B.
fn contents(history: &mut History, now: DateTime<Utc>) -> Vec<String> {
    let messages = history.messages(now, "B", "now");
    messages
        .into_iter()
        .map(|message| message.content)
        .collect()
}

#[test]
fn messages_name_the_device_of_each_turn() {
    let mut history = history(20, &[("kitchen lights on", 1)]);
    let message = |role, content: &str| ChatMessage {
        role,
        content: content.into(),
    };
    assert_eq!(
        history.messages(now(), "B", "what did A say?"),
        [
            message("user", "[A] kitchen lights on"),
            message("assistant", "reply to kitchen lights on"),
            message("user", "[B] what did A say?"),
        ]
    );
}

#[test]
fn old_turns_are_left_out() {
    // The turn with an age of exactly 10 minutes is also too old.
    let mut history = history(20, &[("too old", 12), ("limit", 10), ("recent", 5)]);
    assert_eq!(
        contents(&mut history, now()),
        ["[A] recent", "reply to recent", "[B] now"]
    );
}

#[test]
fn only_the_last_turns_are_used() {
    let mut history = history(2, &[("one", 4), ("two", 3), ("three", 2)]);
    assert_eq!(
        contents(&mut history, now()),
        [
            "[A] two",
            "reply to two",
            "[A] three",
            "reply to three",
            "[B] now"
        ]
    );
}

#[test]
fn a_turn_becomes_too_old_with_time() {
    let mut history = history(20, &[("recent", 1)]);
    let later = now() + TimeDelta::minutes(30);
    assert_eq!(contents(&mut history, later), ["[B] now"]);
}
