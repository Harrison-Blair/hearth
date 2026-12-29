//! Turns: pieces, memory, several devices, and slow or closed chats.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{StreamExt, stream};
use hearth_protocol::ServerMessage;
use serde_json::json;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

use crate::support::{Hearth, Model, finish, piece, reply, slowly, streamed};

#[tokio::test]
async fn a_reply_comes_in_pieces_and_then_ends() {
    let hearth = Hearth::start(&Model::replying(&["Hello ", "world"]).await).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("turn-1", "hi").await;
    let turn_id = || "turn-1".to_owned();
    for text in ["Hello ", "world"] {
        let (turn_id, text) = (turn_id(), text.to_owned());
        assert_eq!(
            client.receive().await,
            ServerMessage::ReplyDelta { turn_id, text }
        );
    }
    let turn_id = turn_id();
    assert_eq!(client.receive().await, ServerMessage::ReplyDone { turn_id });
}

#[tokio::test]
async fn a_piece_is_sent_before_the_reply_is_complete() {
    let model = Model::start(|_| async {
        slowly(vec![(0, piece("first")), (3000, piece("last") + &finish())])
    })
    .await;
    let hearth = Hearth::start(&model).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("t1", "hi").await;
    let first = timeout(Duration::from_secs(2), client.receive()).await;
    let (turn_id, text) = ("t1".into(), "first".into());
    assert_eq!(first.unwrap(), ServerMessage::ReplyDelta { turn_id, text });
}

/// Without `TCP_NODELAY` the network holds a small message back for 40 ms.
#[tokio::test]
async fn pieces_leave_at_once() {
    let hearth = Hearth::start(&Model::replying(&["a", "b", "c"]).await).await;
    let mut client = hearth.sign_in("desk").await;
    let mut times = Vec::new();
    for _ in 0..15 {
        let start = Instant::now();
        client.ask("t", "hi").await.unwrap();
        times.push(start.elapsed());
    }
    // The first turns are fast in any case. A busy computer can slow down some turns.
    let fastest = times[5..].iter().min().unwrap();
    assert!(*fastest < Duration::from_millis(30), "{times:?}");
}

#[tokio::test]
async fn a_device_gets_the_turns_of_another_device() {
    let model = Model::replying(&["noted"]).await;
    let hearth = Hearth::start(&model).await;
    let mut kitchen = hearth.sign_in("A").await;
    kitchen.ask("a-1", "kitchen lights on").await.unwrap();
    drop(kitchen);
    let mut desk = hearth.sign_in("B").await;
    desk.ask("b-1", "what did A say?").await.unwrap();

    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["model"], "stub-model");
    assert_eq!(requests[1]["stream"], true);
    assert_eq!(
        requests[1]["messages"],
        json!([
            {"role": "user", "content": "[A] kitchen lights on"},
            {"role": "assistant", "content": "noted"},
            {"role": "user", "content": "[B] what did A say?"},
        ])
    );
}

/// The server needs time to copy and to log a long reply. With several threads, the next
/// question can come before the end of that, but not every time.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_right_after_a_reply_can_use_it() {
    let model = Model::start(|request| async move {
        if request.question().starts_with("[B]") {
            return reply(&["a story"]);
        }
        let mut parts = vec![(0, piece(&"a".repeat(8192))); 200];
        // Until then, the client has read all pieces and waits for the end.
        parts.push((50, finish()));
        slowly(parts)
    })
    .await;
    let hearth = Hearth::with_settings(&model, "history: {max_turns: 1}\n").await;
    let mut kitchen = hearth.sign_in("A").await;
    hearth.log().wait_for("connected", 1).await;
    let mut desk = hearth.sign_in("B").await;
    hearth.log().wait_for("connected", 2).await;
    for _ in 0..20 {
        kitchen.ask("a-1", "a long story").await.unwrap();
        desk.ask("b-1", "what did A say?").await.unwrap();
        let request = model.requests().pop().unwrap();
        assert_eq!(request["messages"][0]["content"], "[A] a long story");
    }
}

#[tokio::test]
async fn turns_do_not_wait_for_each_other() {
    let release = Arc::new(Notify::new());
    let model = Model::start(move |request| {
        let release = release.clone();
        async move {
            if request.question().contains("slow") {
                release.notified().await;
                reply(&["slow reply"])
            } else {
                release.notify_one();
                reply(&["fast reply"])
            }
        }
    })
    .await;
    let hearth = Hearth::start(&model).await;
    let mut slow = hearth.sign_in("A").await;
    let mut fast = hearth.sign_in("B").await;
    slow.say("slow-1", "slow question").await;
    while model.requests().is_empty() {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(fast.ask("fast-1", "fast").await.unwrap(), "fast reply");
    assert_eq!(slow.outcome("slow-1").await.unwrap(), "slow reply");
    for request in model.requests() {
        assert_eq!(request["messages"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn two_turns_of_one_device_do_not_wait_for_each_other() {
    let model = Model::start(|request| async move {
        if request.question().contains("slow") {
            slowly(vec![(500, piece("slow reply") + &finish())])
        } else {
            reply(&["fast reply"])
        }
    })
    .await;
    let hearth = Hearth::start(&model).await;
    let mut client = hearth.sign_in("desk").await;
    client.say("slow-1", "slow question").await;
    client.say("fast-1", "fast question").await;
    assert_eq!(client.outcome("fast-1").await.unwrap(), "fast reply");
    assert_eq!(client.outcome("slow-1").await.unwrap(), "slow reply");
}

/// 64 MB, more than the network of this computer keeps for a client that does not read.
fn big_reply() -> impl futures_util::Stream<Item = String> + Send {
    stream::iter(0..640)
        .map(|_| piece(&"x".repeat(100_000)))
        .chain(stream::iter([finish()]))
}

#[tokio::test]
async fn a_chat_that_does_not_read_blocks_only_itself() {
    let model = Model::start(|request| async move {
        if request.question().contains("big") {
            streamed(big_reply())
        } else {
            reply(&["ok"])
        }
    })
    .await;
    let hearth = Hearth::with_settings(&model, "llm: {timeout_s: 1}\n").await;
    let mut slow = hearth.sign_in("A").await;
    let mut other = hearth.sign_in("B").await;
    slow.say("t1", "big").await;
    // Longer than the limit for the model, which is not the slow one here.
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(other.ask("t2", "hi").await.unwrap(), "ok");
    let replies = hearth.log().of("reply");
    assert_eq!(replies.len(), 1, "the big reply did not wait");
    assert_eq!(slow.outcome("t1").await.unwrap().len(), 64_000_000);
}

/// Reports when the request to the model is over.
struct OnDrop(Arc<Notify>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[tokio::test]
async fn a_closed_chat_cancels_its_turn_and_leaves_no_memory() {
    let cancelled = Arc::new(Notify::new());
    let model = {
        let cancelled = cancelled.clone();
        Model::start(move |request| {
            let end = OnDrop(cancelled.clone());
            async move {
                if request.question().contains("long") {
                    let endless = stream::once(async { piece("partial") });
                    streamed(endless.chain(stream::once(async move {
                        let _end = end;
                        std::future::pending().await
                    })))
                } else {
                    reply(&["ok"])
                }
            }
        })
        .await
    };
    let hearth = Hearth::start(&model).await;
    let mut desk = hearth.sign_in("desk").await;
    desk.say("t1", "a long story").await;
    desk.receive().await;
    desk.0.close(None).await.unwrap();
    timeout(Duration::from_secs(3), cancelled.notified())
        .await
        .expect("the request to the model ends");
    hearth.log().wait_for("disconnected", 1).await;
    assert!(hearth.log().of("reply").is_empty());
    assert!(hearth.log().of("llm_error").is_empty());

    let mut kitchen = hearth.sign_in("kitchen").await;
    kitchen.ask("t2", "hi").await.unwrap();
    assert_eq!(
        model.requests()[1]["messages"],
        json!([{"role": "user", "content": "[kitchen] hi"}])
    );
}
