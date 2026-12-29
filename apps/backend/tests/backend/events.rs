use std::fs;

use hearth_backend::events::{Event, EventLog};

use crate::support::{Hearth, Model};

#[tokio::test]
async fn the_log_has_each_event_of_a_connection_and_only_grows() {
    let hearth = Hearth::start(&Model::replying(&["po", "ng"]).await).await;
    let token = hearth.devices().add("desk").unwrap();
    let mut before = String::new();
    for (count, turn_id, text) in [(1, "t1", "ping"), (2, "t2", "ping again")] {
        let mut client = crate::support::Client::connect(&hearth.url()).await;
        client.hello("desk", &token).await;
        assert_eq!(client.ask(turn_id, text).await.unwrap(), "pong");
        client.0.close(None).await.unwrap();
        hearth.log().wait_for("disconnected", count).await;
        let after = hearth.log().text();
        assert!(after.starts_with(&before));
        before = after;
    }
    assert!(!before.contains(&token));

    let records = hearth.log().records();
    let events: Vec<_> = records.iter().map(|record| &record["event"]).collect();
    let once = ["connected", "user_text", "reply", "disconnected"];
    assert_eq!(events, [once, once].concat());
    assert!(records.iter().all(|record| record["device_id"] == "desk"));
    assert_eq!(records[5]["turn_id"], "t2");
    assert_eq!(records[5]["text"], "ping again");
    assert_eq!(records[6]["turn_id"], "t2");
    assert_eq!(records[6]["text"], "pong");
}

/// The fields, their order and the time are as in the Python version.
#[test]
fn a_line_has_a_fixed_form_and_the_day_is_in_utc() {
    let folder = tempfile::tempdir().unwrap();
    let log = EventLog::new(folder.path().join("data/events"));
    let now = "2025-03-04T23:06:07.123456-05:00";
    let now = now.parse().unwrap();
    let rejected = Event::AuthRejected {
        device_id: None,
        reason: "malformed",
    };
    log.write(now, rejected).unwrap();
    let asked = Event::UserText {
        device_id: "desk",
        turn_id: "t1",
        text: "Grüße \"x\"\n",
    };
    log.write(now, asked).unwrap();
    let text = fs::read_to_string(folder.path().join("data/events/2025-03-05.jsonl")).unwrap();
    assert_eq!(
        text,
        r#"{"ts":"2025-03-05T04:06:07.123456+00:00","event":"auth_rejected","device_id":null,"reason":"malformed"}
{"ts":"2025-03-05T04:06:07.123456+00:00","event":"user_text","device_id":"desk","turn_id":"t1","text":"Grüße \"x\"\n"}
"#
    );
}
