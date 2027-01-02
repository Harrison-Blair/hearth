//! What the model gets with each question.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::sleep;

use crate::support::{Model, ask, command, folder, reply, settings, start};

fn turn(question: &str, reply: &str) -> [Value; 2] {
    [
        json!({"role": "user", "content": question}),
        json!({"role": "assistant", "content": reply}),
    ]
}

#[tokio::test]
async fn the_model_gets_exactly_the_typed_text_and_the_turns_before() {
    let model = Model::replying(&["Hi ", "there."]).await;
    ask(&model, "  Grüße, \"x\" \\n [desk]\t \nand now?\n").await;
    let first = "  Grüße, \"x\" \\n [desk]\t ";
    let [question, reply] = turn(first, "Hi there.");
    let second = json!({"role": "user", "content": "and now?"});
    assert_eq!(
        model.requests(),
        [
            json!({"model": "stub-model", "stream": true, "messages": [question]}),
            json!({"model": "stub-model", "stream": true, "messages": [question, reply, second]}),
        ]
    );
}

#[tokio::test]
async fn only_the_last_20_turns_are_used() {
    let model = Model::start(|request| async move {
        let text = format!("reply {}", request.number);
        reply(&[&text])
    })
    .await;
    let input: String = (1..=22).map(|number| format!("{number}\n")).collect();
    ask(&model, &input).await;
    let messages = |turns: std::ops::RangeInclusive<usize>, question: &str| {
        let mut messages: Vec<Value> = turns
            .flat_map(|number| turn(&number.to_string(), &format!("reply {number}")))
            .collect();
        messages.push(json!({"role": "user", "content": question}));
        json!(messages)
    };
    let requests = model.requests();
    assert_eq!(requests.len(), 22);
    assert_eq!(requests[20]["messages"], messages(1..=20, "21"));
    assert_eq!(requests[21]["messages"], messages(2..=21, "22"));
}

/// The chat once forgot a turn after 10 minutes. Only the real clock can show that.
#[tokio::test]
#[ignore = "takes 11 minutes"]
async fn a_turn_does_not_become_too_old() {
    let model = Model::replying(&["noted"]).await;
    let folder = folder(&settings(&model.url));
    let mut chat = start(&mut command(folder.path()));
    let mut input = chat.stdin.take().unwrap();
    input.write_all(b"first\n").await.unwrap();
    sleep(Duration::from_secs(11 * 60)).await;
    input.write_all(b"second\n").await.unwrap();
    drop(input);
    let mut output = String::new();
    let mut screen = chat.stdout.take().unwrap();
    screen.read_to_string(&mut output).await.unwrap();
    assert_eq!(output, "> noted\n> noted\n> ");
    let [question, reply] = turn("first", "noted");
    let second = json!({"role": "user", "content": "second"});
    assert_eq!(
        model.requests()[1]["messages"],
        json!([question, reply, second])
    );
}
