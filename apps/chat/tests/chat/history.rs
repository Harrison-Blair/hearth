//! What the model gets with each question.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::sleep;

use crate::support::{Model, ask, command, folder, reply, run, settings, start};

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
    let request = |messages: Value| {
        json!({
            "model": "stub-model",
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
        })
    };
    assert_eq!(
        model.requests(),
        [
            request(json!([question])),
            request(json!([question, reply, second])),
        ]
    );
}

#[tokio::test]
async fn the_model_gets_all_turns_before_the_question() {
    let model = Model::start(|request| async move {
        let text = format!("reply {}", request.number);
        reply(&[&text])
    })
    .await;
    let input: String = (1..=30).map(|number| format!("{number}\n")).collect();
    assert_eq!(ask(&model, &input).await, "");
    let mut messages: Vec<Value> = (1..=29)
        .flat_map(|number| turn(&number.to_string(), &format!("reply {number}")))
        .collect();
    messages.push(json!({"role": "user", "content": "30"}));
    assert_eq!(model.requests()[29]["messages"], json!(messages));
}

#[tokio::test]
async fn clear_starts_a_new_conversation() {
    for line in ["/clear", " \t/clear  "] {
        let model = Model::replying(&["ok"]).await;
        let folder = folder(&settings(&model.url));
        let input = format!("one\n{line}\ntwo\nthree\n");
        let result = run(&mut command(folder.path()), &input).await;
        let output = "> ok\n> New conversation.\n> ok\n> ok\n> ";
        assert_eq!(result, (Some(0), output.into(), String::new()));
        // The new conversation has a memory too.
        assert_eq!(model.questions(), ["one", "two", "three"]);
        let [question, reply] = turn("two", "ok");
        let third = json!({"role": "user", "content": "three"});
        assert_eq!(model.requests()[1]["messages"], json!([question]));
        assert_eq!(
            model.requests()[2]["messages"],
            json!([question, reply, third])
        );
    }
}

#[tokio::test]
async fn other_lines_with_a_slash_are_questions() {
    let model = Model::replying(&["ok"]).await;
    let lines = ["/help", "/clear now", "/clearing", "what is /clear"];
    ask(&model, &lines.join("\n")).await;
    assert_eq!(model.questions(), lines);
    let messages = model.requests()[3]["messages"].clone();
    assert_eq!(messages.as_array().unwrap().len(), 7);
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
