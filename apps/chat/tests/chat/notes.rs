//! The notes about a conversation that is too long for the model.

use serde_json::{Value, json};

use crate::support::{
    Model, ask, command, cut, failure, finish, folder, piece, run, settings, started, usage,
};

const NO_ROOM: &str = "note: The model had no room for the full reply. \
                       Enter /clear to start a new conversation.\n";
const PART_DROPPED: &str = "note: The conversation is too long for the model. \
                            It no longer knows the oldest part. \
                            Enter /clear to start a new one.\n";

/// A model that gives these replies, one after the other.
async fn model(replies: &[String]) -> Model {
    let replies = replies.to_vec();
    Model::start(move |request| {
        let reply = replies[request.number - 1].clone() + "data: [DONE]\n\n";
        async { started(vec![reply]) }
    })
    .await
}

/// A full reply, and the size of its request.
fn full(prompt_tokens: u64) -> String {
    piece("full") + &finish() + &usage(prompt_tokens)
}

/// The texts of the messages in a request.
fn texts(request: &Value) -> Vec<&str> {
    let messages = request["messages"].as_array().unwrap().iter();
    messages
        .map(|message| message["content"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_cut_reply_has_a_note_and_stays_in_the_memory() {
    // The service also dropped a part of the second request. One note is enough.
    let model = model(&[full(100), piece("partial") + &cut() + &usage(90), full(120)]).await;
    let folder = folder(&settings(&model.url));
    let result = run(&mut command(folder.path()), "one\ntwo\nthree\n").await;
    let output = "> full\n> partial\n> full\n> ";
    assert_eq!(result, (Some(0), output.into(), NO_ROOM.into()));
    assert_eq!(
        texts(&model.requests()[2]),
        ["one", "full", "two", "partial", "three"]
    );
}

#[tokio::test]
async fn a_cut_reply_without_text_has_a_note_and_is_forgotten() {
    // The third request is smaller than the second one, because it does not contain it.
    let model = model(&[full(10), cut() + &usage(50), full(20)]).await;
    let folder = folder(&settings(&model.url));
    let result = run(&mut command(folder.path()), "one\ntwo\nthree\n").await;
    assert_eq!(
        result,
        (Some(0), "> full\n> \n> full\n> ".into(), NO_ROOM.into())
    );
    assert_eq!(texts(&model.requests()[2]), ["one", "full", "three"]);
}

#[tokio::test]
async fn a_request_that_does_not_grow_has_a_note() {
    // The size goes up and down when the service drops a part of each request.
    for (sizes, notes) in [
        (&[100, 99][..], 1),
        (&[100, 100], 1),
        (&[100, 90, 95], 2),
        (&[100, 101, 102], 0),
    ] {
        let model = model(&sizes.iter().map(|&size| full(size)).collect::<Vec<_>>()).await;
        let errors = ask(&model, &"question\n".repeat(sizes.len())).await;
        assert_eq!(errors, PART_DROPPED.repeat(notes), "{sizes:?}");
    }
}

#[tokio::test]
async fn after_clear_a_small_request_has_no_note() {
    let model = model(&[full(100), full(90), full(10), full(20)]).await;
    let errors = ask(&model, "one\ntwo\n/clear\nthree\nfour\n").await;
    // Only the second question has it.
    assert_eq!(errors, PART_DROPPED);
}

#[tokio::test]
async fn a_service_that_sends_no_size_gives_no_note() {
    let silent = piece("full") + &finish();
    let empty = silent.clone() + "data: {\"choices\": [], \"usage\": null}\n\n";
    for reply in [silent, empty] {
        let model = model(&[reply.clone(), reply.clone(), reply]).await;
        assert_eq!(ask(&model, "one\ntwo\nthree\n").await, "");
        assert_eq!(model.requests().len(), 3);
    }
}

/// The next request can be smaller than the failed one.
#[tokio::test]
async fn a_failed_question_does_not_count() {
    let model = Model::start(|request| async move {
        match request.number {
            1 => started(vec![full(10)]),
            2 => failure(400, &[]),
            3 => started(vec![piece("partial") + &usage(50)]),
            _ => started(vec![full(20)]),
        }
    })
    .await;
    let errors = ask(&model, "one\ntwo\nthree\nfour\n").await;
    assert!(!errors.contains("note:"), "{errors}");
    assert_eq!(errors.matches("error [").count(), 2);
    assert_eq!(
        model.requests()[3]["messages"],
        json!([
            {"role": "user", "content": "one"},
            {"role": "assistant", "content": "full"},
            {"role": "user", "content": "four"},
        ])
    );
}
