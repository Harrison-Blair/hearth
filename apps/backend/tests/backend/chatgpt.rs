//! The sign-in with ChatGPT and its renewal.

use std::fs::{self, File, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use hearth_backend::chatgpt::ChatGptError;
use jsonwebtoken::{Algorithm, EncodingKey};
use serde_json::{Value, json};
use tokio::join;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use url::Url;

use crate::openai::{Computer, ISSUED, OFFLINE, PLAN, new_key};
use crate::support::until;

/// The parts of the file that a renewal does not change.
fn registration(file: &Value) -> [&Value; 3] {
    ["ext_agent_host_id", "client_id", "subject"].map(|name| &file[name])
}

async fn wait_for_renewal(computer: &Computer) {
    until(|| !computer.openai.renewals().is_empty()).await;
}

#[tokio::test]
async fn the_first_sign_in_registers_hearth_and_the_next_one_uses_the_same_ids() {
    let computer = Computer::signed_in().await;
    let first = computer.file();
    computer.sign_in().await.unwrap();

    let links = computer.openai.links();
    assert_eq!(links[0]["client_id"], "dynamic_agent_client");
    assert_eq!(links[0]["agent_name_hint"], "hearth");
    let host = &links[0]["ext_agent_host_id"];
    assert!(host.starts_with("urn:uuid:"), "{host}");
    assert_eq!(links[1]["client_id"], ISSUED);
    assert_eq!(links[1]["ext_agent_host_id"], *host);
    assert!(!links[1].contains_key("agent_name_hint"));
    for link in &links {
        assert_eq!(link["response_type"], "code");
        assert_eq!(link["resource"], "https://api.openai.com/v1");
        assert_eq!(link["code_challenge_method"], "S256");
        let scopes = "openid profile email offline_access resource.invoke \
                      chatgpt.tokens.use.direct";
        assert_eq!(link["scope"], scopes);
        for absent in ["prompt", "id_token_hint", "login_hint"] {
            assert!(!link.contains_key(absent), "{absent}");
        }
    }
    for value in ["state", "nonce", "code_challenge"] {
        assert_ne!(links[0][value], links[1][value]);
    }
    for exchange in computer.openai.exchanges() {
        assert_eq!(exchange["client_id"], ISSUED);
    }
    assert_eq!(registration(&computer.file()), registration(&first));
    assert_eq!(computer.chatgpt().access_token().await.unwrap(), "access-2");
}

#[tokio::test]
async fn a_wrong_answer_is_refused_and_the_saved_sign_in_stays() {
    let past = json!({"exp": 1});
    let cases = [
        (
            vec![("client_id", "oaiapp_2")],
            json!({}),
            "another registration",
        ),
        (vec![("code", "")], json!({}), "no code"),
        (vec![("code", "code-2")], json!({}), "invalid_grant"),
        (vec![("error", "server_error")], json!({}), "server_error"),
        (
            vec![],
            json!({"nonce": "other"}),
            "belongs to another sign-in",
        ),
        (vec![], json!({"nonce": null}), "belongs to another sign-in"),
        (vec![], json!({"sub": "user-2"}), "not the ChatGPT account"),
        (vec![], json!({"aud": "oaiapp_2"}), "ID token is not valid"),
        (
            vec![],
            json!({"iss": "https://example.com"}),
            "ID token is not valid",
        ),
        (vec![], past, "ID token is not valid"),
    ];
    let computer = Computer::signed_in().await;
    let before = computer.file();
    for (callback, claims, message) in cases {
        let case = format!("{callback:?} {claims}");
        computer.openai.answers().callback = callback;
        computer.openai.answers().claims = claims;
        let error = computer.sign_in().await.expect_err(&case).to_string();
        assert!(error.contains(message), "{case}: {error}");
        for token in ["access-", "refresh-"] {
            assert!(!error.contains(token), "{case}: {error}");
        }
        assert_eq!(computer.file(), before, "{case}");
    }
}

/// The browser can still have a page of an earlier sign-in.
#[tokio::test]
async fn an_old_link_does_not_end_the_sign_in() {
    let computer = Computer::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let callback = format!("http://{}/auth/callback", listener.local_addr().unwrap());
    let (sender, link) = oneshot::channel();
    let chatgpt = computer.chatgpt();
    let sign_in = chatgpt.sign_in(listener, |link| sender.send(link.clone()).unwrap());
    let browser = async {
        let link = link.await.unwrap();
        for old in [
            "state=old&code=code-1&client_id=oaiapp_2",
            "state=old&error=access_denied",
            "code=code-1&client_id=oaiapp_2",
        ] {
            let page = reqwest::get(format!("{callback}?{old}")).await.unwrap();
            let page = page.text().await.unwrap();
            assert!(page.contains("This link is old"), "{old}: {page}");
        }
        computer.openai.clone().browse(link).await;
    };
    let (result, ()) = join!(sign_in, browser);
    result.unwrap();
    assert_eq!(computer.openai.exchanges().len(), 1);
    assert_eq!(computer.file()["client_id"], ISSUED);
}

/// Two sign-ins at the same time could save an older result over a newer one.
#[tokio::test]
async fn a_sign_in_keeps_its_port_until_it_has_saved_the_result() {
    let computer = Computer::signed_in().await;
    // Another program holds the lock, so the sign-in waits before it saves.
    let lock = File::open(computer.path().with_extension("lock")).unwrap();
    lock.lock().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let browse = |link: &Url| {
        tokio::spawn(computer.openai.clone().browse(link.clone()));
    };
    let chatgpt = computer.chatgpt();
    let sign_in = chatgpt.sign_in(listener, browse);
    let second = async {
        until(|| computer.openai.exchanges().len() == 2).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(computer.file()["access"]["access_token"], "access-1");
        let second = TcpListener::bind(address).await;
        lock.unlock().unwrap();
        second
    };
    let (result, second) = join!(sign_in, second);
    result.unwrap();
    assert_eq!(second.unwrap_err().kind(), ErrorKind::AddrInUse);
    assert_eq!(computer.file()["access"]["access_token"], "access-2");
    TcpListener::bind(address).await.unwrap();
}

#[tokio::test]
async fn only_an_id_token_with_the_signature_of_openai_counts() {
    let secret = EncodingKey::from_secret(b"a secret of somebody else").unwrap();
    for (key, algorithm) in [
        (new_key(), Algorithm::RS256),
        (new_key(), Algorithm::RS512),
        (secret, Algorithm::HS256),
    ] {
        let computer = Computer::new().await;
        computer.openai.answers().key = key;
        computer.openai.answers().algorithm = algorithm;
        let error = computer.sign_in().await.unwrap_err().to_string();
        assert!(error.contains("ID token is not valid"), "{error}");
        assert!(computer.chatgpt().access_token().await.is_err());
    }
    // The right key, but not with the one algorithm that hearth accepts.
    let computer = Computer::new().await;
    computer.openai.answers().algorithm = Algorithm::RS512;
    let error = computer.sign_in().await.unwrap_err().to_string();
    assert!(error.contains("ID token is not valid"), "{error}");
}

#[tokio::test]
async fn the_first_sign_in_needs_an_issued_client_id() {
    for issued in ["", "dynamic_agent_client"] {
        let computer = Computer::new().await;
        computer.openai.answers().callback = vec![("client_id", issued)];
        let error = computer.sign_in().await.unwrap_err().to_string();
        assert!(error.contains("did not issue a client ID"), "{error}");
        assert!(computer.openai.exchanges().is_empty());
    }
}

#[tokio::test]
async fn a_failed_first_sign_in_does_not_lead_to_a_second_registration() {
    let computer = Computer::new().await;
    computer.openai.answers().refusal = Some((500, json!({"detail": "no code-1"})));
    let error = computer.sign_in().await.unwrap_err().to_string();
    assert!(
        error.ends_with("Error code: 500 - no [REDACTED]"),
        "{error}"
    );
    computer.openai.answers().refusal = None;
    computer.sign_in().await.unwrap();
    let links = computer.openai.links();
    assert_eq!(links[1]["client_id"], ISSUED);
    assert_eq!(links[1]["ext_agent_host_id"], links[0]["ext_agent_host_id"]);
}

#[tokio::test]
async fn without_the_plan_permission_the_next_sign_in_asks_again() {
    let all = Computer::new().await.openai.answers().scope.clone();
    // The second answer has no refresh token.
    for scope in [&*all.replace(PLAN, ""), "openid profile email"] {
        let computer = Computer::new().await;
        computer.openai.answers().scope = scope.into();
        let error = computer.sign_in().await.unwrap_err().to_string();
        assert!(error.contains("may not use your ChatGPT plan"), "{error}");
        let file = computer.file();
        assert_eq!(file["access"], json!({"state": "without_plan"}));
        assert_eq!(file["client_id"], ISSUED);
        assert_eq!(file["subject"], "user-1");
        let error = computer.chatgpt().access_token().await.unwrap_err();
        assert!(matches!(error, ChatGptError::SignInEnded(_)), "{error}");

        computer.openai.answers().scope = all.clone();
        computer.sign_in().await.unwrap();
        let link = &computer.openai.links()[1];
        assert_eq!(link["client_id"], ISSUED);
        assert_eq!(link["prompt"], "consent");
        assert_eq!(computer.chatgpt().access_token().await.unwrap(), "access-2");
    }
}

#[tokio::test]
async fn an_id_token_is_also_checked_without_the_plan_permission() {
    let computer = Computer::new().await;
    computer.openai.answers().scope = "openid profile email".into();
    computer.openai.answers().claims = json!({"nonce": "other"});
    let error = computer.sign_in().await.unwrap_err().to_string();
    assert!(error.contains("belongs to another sign-in"), "{error}");
    let file = computer.file();
    assert_eq!(file["access"], json!({"state": "not_signed_in"}));
    assert_eq!(file["subject"], Value::Null);
}

#[tokio::test]
async fn the_plan_permission_needs_a_refresh_token() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    let before = computer.file();
    let scope = computer.openai.answers().scope.clone();
    computer.openai.answers().scope = scope.replace(OFFLINE, "");

    let error = computer.sign_in().await.unwrap_err().to_string();
    assert_eq!(error, "OpenAI sent no refresh token");
    assert_eq!(computer.file(), before);

    // The fake accepts only the last refresh token, which this file does not have.
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    let before = computer.file();
    computer.openai.answers().scope = scope.replace(OFFLINE, "");
    let error = computer.chatgpt().access_token().await.unwrap_err();
    assert!(matches!(error, ChatGptError::Unavailable(_)), "{error}");
    assert_eq!(error.to_string(), "OpenAI sent no refresh token");
    assert_eq!(computer.file(), before);
}

/// The user can take the permission back in the settings of ChatGPT.
#[tokio::test]
async fn a_renewal_without_the_plan_permission_needs_a_new_sign_in() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    let scope = computer.openai.answers().scope.clone();
    computer.openai.answers().scope = scope.replace(PLAN, "");
    let chatgpt = computer.chatgpt();
    for _ in 0..2 {
        let error = chatgpt.access_token().await.unwrap_err();
        assert!(matches!(error, ChatGptError::SignInEnded(_)), "{error}");
    }
    assert_eq!(computer.openai.renewals().len(), 1);
    assert_eq!(computer.file()["access"], json!({"state": "without_plan"}));

    computer.openai.answers().scope = scope;
    computer.openai.answers().expires_in = 3600;
    computer.sign_in().await.unwrap();
    assert_eq!(computer.openai.links()[1]["prompt"], "consent");
    assert_eq!(chatgpt.access_token().await.unwrap(), "access-3");
}

#[tokio::test]
async fn a_refusal_in_the_browser_names_the_plan() {
    let computer = Computer::new().await;
    computer.openai.answers().callback = vec![("error", "access_denied"), ("code", "")];
    let error = computer.sign_in().await.unwrap_err().to_string();
    assert!(error.contains("may not use your ChatGPT plan"), "{error}");
    assert!(computer.openai.exchanges().is_empty());
}

#[tokio::test]
async fn a_valid_token_is_used_after_a_restart_without_a_renewal() {
    let computer = Computer::signed_in().await;
    for _ in 0..2 {
        let token = computer.chatgpt().access_token().await.unwrap();
        assert_eq!(token, "access-1");
    }
    assert!(computer.openai.renewals().is_empty());
}

#[tokio::test]
async fn two_questions_at_the_same_time_renew_once() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.openai.answers().expires_in = 3600;
    computer.openai.answers().renewal_time = Duration::from_millis(100);
    let before = computer.file();

    // The second program has the file in common, but no memory.
    let (one, two) = (computer.chatgpt(), computer.chatgpt());
    let (a, b, c) = join!(one.access_token(), one.access_token(), two.access_token());
    for token in [a, b, c] {
        assert_eq!(token.unwrap(), "access-2");
    }
    let renewals = computer.openai.renewals();
    assert_eq!(renewals.len(), 1);
    assert_eq!(renewals[0]["client_id"], ISSUED);
    assert_eq!(renewals[0]["refresh_token"], "refresh-1");
    assert!(!renewals[0].contains_key("scope"));
    let after = computer.file();
    assert_eq!(registration(&after), registration(&before));
    assert_eq!(after["access"]["refresh_token"], "refresh-2");
}

#[tokio::test]
async fn two_questions_at_the_same_time_share_a_failed_renewal() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.openai.answers().expires_in = 3600;
    computer.openai.answers().renewal_time = Duration::from_millis(100);
    computer.openai.answers().refusal = Some((503, json!({})));

    let chatgpt = computer.chatgpt();
    let (a, b) = join!(chatgpt.access_token(), chatgpt.access_token());
    for result in [a, b] {
        let error = result.unwrap_err();
        assert!(matches!(error, ChatGptError::Unavailable(_)), "{error}");
    }
    assert_eq!(computer.openai.renewals().len(), 1);

    // A later question tries again. Here its chat closes, so nobody reads the result.
    let waiting = timeout(Duration::from_millis(20), chatgpt.access_token());
    assert!(waiting.await.is_err());
    chatgpt.finish_renewals().await;
    assert_eq!(computer.openai.renewals().len(), 2);

    computer.openai.answers().refusal = None;
    assert_eq!(chatgpt.access_token().await.unwrap(), "access-2");
    assert_eq!(computer.openai.renewals().len(), 3);
}

/// A question can still have the token from before a new sign-in.
#[tokio::test]
async fn a_question_with_an_older_token_does_not_disturb_a_renewal() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.sign_in().await.unwrap();
    computer.openai.answers().renewal_time = Duration::from_millis(200);
    computer.openai.answers().refusal = Some((503, json!({})));

    let chatgpt = computer.chatgpt();
    let others = async {
        wait_for_renewal(&computer).await;
        let old = chatgpt.renew("access-1".into()).await;
        (old, chatgpt.access_token().await)
    };
    let (first, (old, last)) = join!(chatgpt.access_token(), others);
    assert_eq!(old.unwrap(), ("access-2".into(), false));
    for result in [first, last] {
        let error = result.unwrap_err();
        assert!(matches!(error, ChatGptError::Unavailable(_)), "{error}");
    }
    assert_eq!(computer.openai.renewals().len(), 1);
}

#[tokio::test]
async fn a_renewal_does_not_overwrite_a_new_sign_in() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.openai.answers().expires_in = 3600;
    computer.openai.answers().renewal_time = Duration::from_millis(300);

    let chatgpt = computer.chatgpt();
    let sign_in = async {
        wait_for_renewal(&computer).await;
        computer.sign_in().await.unwrap();
    };
    let (_, ()) = join!(chatgpt.access_token(), sign_in);
    // The sign-in got the second tokens, and the renewal ended later.
    assert_eq!(computer.file()["access"]["refresh_token"], "refresh-2");
    assert_eq!(chatgpt.access_token().await.unwrap(), "access-2");
}

#[tokio::test]
async fn a_file_that_changes_during_a_renewal_stays() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.openai.answers().renewal_time = Duration::from_millis(300);
    let mut other = computer.file();
    other["access"]["access_token"] = "access-other".into();

    let chatgpt = computer.chatgpt();
    let change = async {
        wait_for_renewal(&computer).await;
        fs::write(computer.path(), other.to_string()).unwrap();
    };
    let (token, ()) = join!(chatgpt.access_token(), change);
    assert_eq!(token.unwrap(), "access-other");
    assert_eq!(computer.file(), other);
}

#[tokio::test]
async fn a_renewal_is_saved_when_nobody_waits_for_it() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    computer.openai.answers().expires_in = 3600;
    computer.openai.answers().renewal_time = Duration::from_millis(300);
    let chatgpt = computer.chatgpt();
    let waiting = timeout(Duration::from_millis(100), chatgpt.access_token());
    assert!(waiting.await.is_err());
    assert_eq!(computer.file()["access"]["refresh_token"], "refresh-1");
    chatgpt.finish_renewals().await;
    assert_eq!(computer.file()["access"]["refresh_token"], "refresh-2");
}

#[tokio::test]
async fn only_a_final_refusal_ends_the_sign_in() {
    let nested = |code: &str| json!({"error": {"code": code, "message": "refresh-1"}});
    let cases = [
        (400, json!({"error": "invalid_grant"}), "ended"),
        (400, json!({"error": "invalid_refresh_token"}), "ended"),
        (401, nested("token_expired"), "ended"),
        (401, nested("refresh_token_expired"), "ended"),
        (401, nested("refresh_token_invalidated"), "ended"),
        (401, nested("refresh_token_reused"), "ended"),
        (401, json!({"error": "invalid_client"}), "refused"),
        (403, json!({"detail": "refresh-1"}), "refused"),
        (401, json!({}), "unavailable"),
        (401, json!({"detail": "refresh-1"}), "unavailable"),
        (401, nested("another_code"), "unavailable"),
        (429, json!({}), "unavailable"),
        (500, json!({}), "unavailable"),
        (200, json!({"access_token": "access-2"}), "unavailable"),
    ];
    for (status, body, expected) in cases {
        let case = format!("{status} {body}");
        let computer = Computer::new().await;
        computer.openai.answers().expires_in = 30;
        computer.sign_in().await.unwrap();
        let before = computer.file();
        computer.openai.answers().refusal = Some((status, body));
        let chatgpt = computer.chatgpt();
        let error = chatgpt.access_token().await.expect_err(&case);
        let kind = match error {
            ChatGptError::SignInEnded(_) => "ended",
            ChatGptError::Refused(_) => "refused",
            ChatGptError::Unavailable(_) => "unavailable",
            ChatGptError::AllowanceUsedUp(_) => "used up",
        };
        assert_eq!(kind, expected, "{case}");
        let text = error.to_string();
        assert!(!text.contains("refresh-1"), "{case}: {text}");
        assert!(!text.contains("access-"), "{case}: {text}");

        computer.openai.answers().refusal = None;
        if expected == "ended" {
            assert_eq!(computer.file()["access"], json!({"state": "ended"}));
            chatgpt.access_token().await.unwrap_err();
            assert_eq!(computer.openai.renewals().len(), 1, "{case}");
            // The same server uses the new sign-in.
            computer.openai.answers().expires_in = 3600;
            computer.sign_in().await.unwrap();
            assert_eq!(computer.openai.links()[1]["client_id"], ISSUED);
        } else {
            assert_eq!(computer.file(), before, "{case}");
        }
        assert_eq!(chatgpt.access_token().await.unwrap(), "access-2", "{case}");
    }
}

#[tokio::test]
async fn only_the_owner_can_read_the_file_and_it_is_replaced_in_one_step() {
    let computer = Computer::new().await;
    computer.openai.answers().expires_in = 30;
    computer.sign_in().await.unwrap();
    let mode = || fs::metadata(computer.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(), 0o600);

    // What a crash during an earlier renewal leaves.
    let rest = computer.path().with_extension("json.tmp");
    fs::write(&rest, "{\"ext_agent").unwrap();
    // A program that has the old file open still sees all of it.
    let old = computer.file();
    let open = fs::File::open(computer.path()).unwrap();
    assert_eq!(computer.chatgpt().access_token().await.unwrap(), "access-2");
    assert_eq!(serde_json::from_reader::<_, Value>(open).unwrap(), old);
    assert_eq!(mode(), 0o600);
    assert!(!rest.exists());
}

#[tokio::test]
async fn a_file_that_others_can_use_is_not_used() {
    let computer = Computer::signed_in().await;
    let set = |mode| fs::set_permissions(computer.path(), Permissions::from_mode(mode)).unwrap();
    let path = computer.path().display().to_string();
    let expected = format!("{path} is open to other users; run 'chmod 600 {path}'");
    let chatgpt = computer.chatgpt();
    for mode in [0o644, 0o640, 0o620, 0o602] {
        set(mode);
        assert_eq!(chatgpt.check().unwrap_err().to_string(), expected);
        let error = chatgpt.access_token().await.unwrap_err();
        assert!(matches!(error, ChatGptError::Unavailable(_)), "{error}");
        assert_eq!(error.to_string(), expected);
        assert_eq!(computer.sign_in().await.unwrap_err().to_string(), expected);
    }
    assert_eq!(computer.openai.links().len(), 1);
    set(0o600);
    assert_eq!(chatgpt.access_token().await.unwrap(), "access-1");
}

#[tokio::test]
async fn a_damaged_file_is_an_error_that_does_not_show_a_token() {
    let computer = Computer::signed_in().await;
    fs::write(computer.path(), "{\"access\": \"access-1\"}").unwrap();
    let error = computer.chatgpt().access_token().await.unwrap_err();
    let ChatGptError::Unavailable(error) = error else {
        panic!("{error}");
    };
    assert!(error.contains("chatgpt.json is not a ChatGPT sign-in at line 1"));
    assert!(!error.contains("access-1"), "{error}");
}
