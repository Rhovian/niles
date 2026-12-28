use super::*;
use crate::config::user::FileMcp;
use crate::harness::{acp::socket_dir, permission_peer};
use crate::remote::oidc::tests::{RESOURCE, body, call, fixture_process, register, web_verifier};
use crate::store::{Scope, workers_dir};
use crate::test_support::{
    array, home_dir, only, replace_generation, set_json_field, write_worker_meta,
};
use crate::worker::{PublishedWorker, chat_target};
use camino::Utf8Path;
use std::os::unix::net::UnixListener;
use std::thread;

fn worker(project: &Utf8Path, link: Option<SessionLink>) -> uuid::Uuid {
    let now = chrono::Utc::now();
    write_worker_meta(project, "session", "project:niles-session", now, link);
    replace_generation(&workers_dir(project).unwrap().join("session"), "active")
}

#[tokio::test]
async fn worker_messages_reserve_only_existing_workers_before_lookup() {
    let Some(root) = fixture_process() else {
        return;
    };
    let project = register(&root, "project");
    let fixture = Fixture::new(0);
    let generation = worker(&project, None);
    let busy = Scope::Worker(&project, "session").reserve().unwrap();
    let send = async |id: &str, generation: uuid::Uuid| {
        let url = format!("/api/projects/project/workers/{id}/launches/{generation}/message");
        let request = json_request("POST", &url, "alice", r#"{"text":"hello"}"#);
        fixture.app().oneshot(request).await.unwrap().status()
    };
    for id in ["gone-1", "bad!"] {
        assert_eq!(send(id, generation).await, StatusCode::NOT_FOUND);
    }
    let locks = home_dir().join(".niles/locks");
    assert_eq!(fs::read_dir(locks).unwrap().count(), 1);
    assert_eq!(
        send("session", generation).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let config = FileMcp {
        resource: RESOURCE.into(),
        port: None,
        interactive_issuer: None,
    };
    let app = mcp::router(web_verifier(), config, mcp::LeadTools::new()).unwrap();
    let token = authorization("alice", RESOURCE);
    let args = json!({"project":"project", "worker_id":"session", "generation":generation, "text":"hello"});
    let bearer = token.strip_prefix("Bearer ").unwrap();
    let reply = call(&app, bearer, "message_worker", args).await;
    assert_eq!(json_field(&body(reply).await, "/error/code"), -32603);
    let bare = json!({"project":"project","worker_id":"session"});
    let missing = body(call(&app, bearer, "close_worker", bare).await).await;
    assert_eq!(
        missing.pointer("/result/isError"),
        Some(&json!(true)),
        "{missing}"
    );
    assert!(missing.to_string().contains("generation"), "{missing}");
    let lookup = root.join("looked-up");
    assert!(!lookup.exists(), "lookup before reservation");
    drop(busy);
    chat::with_worker_input("project", "session", generation, None, |chat| {
        let text = message::Message::from_text(":approve 100 yes".into())?;
        message::deliver(chat.unwrap(), text, None, |_, pane, _| {
            assert!(pane.to_string().contains("renamed"));
            assert!(Scope::Worker(&project, "session").reserve().is_err());
            Ok(())
        })
    })
    .unwrap();
    assert!(lookup.exists());
    let selected = PublishedWorker::find(&project, "session", generation)
        .unwrap()
        .unwrap();
    replace_generation(&selected.worker_dir, "active");
    let stale = chat_target(&selected, &project, None);
    assert!(
        matches!(stale, Err(error) if matches!(error.downcast_ref::<OwnershipError>(), Some(OwnershipError::StaleWorker)))
    );

    assert_eq!(send("session", generation).await, StatusCode::CONFLICT);
    for tool in ["close_worker", "message_worker"] {
        let mut args = json!({"project":"project","worker_id":"session","generation":generation});
        if tool == "message_worker" {
            set_json_field(&mut args, "text", "late".into());
        }
        let result = body(call(&app, bearer, tool, args).await).await;
        assert_eq!(
            json_field(&result, "/result/content/0/text"),
            "Worker selection is stale"
        );
    }
    write_worker_meta(&project, "lost", "project:gone", chrono::Utc::now(), None);
    let generation = replace_generation(&workers_dir(&project).unwrap().join("lost"), "active");
    assert_eq!(
        send("lost", generation).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let args =
        json!({"project":"project", "worker_id":"lost", "generation":generation, "text":"hello"});
    let reply = body(call(&app, bearer, "message_worker", args).await).await;
    assert_eq!(json_field(&reply, "/result/isError"), &json!(true));
    let message = json_field(&reply, "/result/content/0/text");
    assert_eq!(message, "Agent pane is unavailable");
}

#[tokio::test]
async fn permissions_follow_live_requests_even_when_the_peer_reuses_an_id() {
    let Some(root) = fixture_process() else {
        return;
    };
    let project = register(&root, "project");
    atomic_write(project.join("live"), "").unwrap();
    let workers = workers_dir(&project).unwrap();
    fs::create_dir_all(&workers).unwrap();
    let (dir, finish) = permission_peer(&workers);
    let link = Some(SessionLink::Acp { dir: dir.clone() });
    let generation = worker(&project, link.clone());
    // The shared fixture starts as a lead. Bind its opening to the synthetic worker.
    let journal = dir.join("transcript.jsonl");
    let turns = fs::read_to_string(&journal).unwrap();
    let (first, rest) = turns.split_once('\n').unwrap();
    let mut opening: Value = serde_json::from_str(first).unwrap();
    *opening.pointer_mut("/binding/generation").unwrap() = json!(generation);
    atomic_write(journal, format!("{opening}\n{rest}")).unwrap();
    let fixture = Fixture::new(0);
    let observer = &fixture.state.push_observer;
    {
        let mut records = fixture.records.lock().unwrap();
        let lead = only_mut(&mut records);
        lead.waiting = false;
        lead.meta.session_link = link;
    }
    let poll = || push::poll(observer, || Ok(fixture.push_sessions())).unwrap();
    assert_eq!(only(&poll()).reason, push::Reason::Permission);
    // Lose a connected runner before its reply. Recovery must not replay the push.
    let socket = socket_dir(&dir).join("rpc");
    let live = socket.with_extension("live");
    fs::rename(&socket, &live).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = thread::spawn(move || drop(listener.accept().unwrap()));
    assert!(poll().is_empty());
    peer.join().unwrap();
    fs::rename(live, socket).unwrap();
    assert!(poll().is_empty());

    let base = format!("/api/projects/project/workers/session/launches/{generation}");
    let mut reader = fixture.events("bob", &base).await;
    assert!(event(&mut reader).await.1.get("permissions").is_none());
    let (_, snapshot) = event(&mut fixture.events("alice", LEAD).await).await;
    let request = json_field(&snapshot, "/permissions/0");
    let first = json_field(request, "/instance");
    assert_eq!(
        request,
        &json!({"instance":first, "title":"Allow fixture",
        "options":[{"name":"Allow once","kind":"allow_once"}]})
    );
    let post = async |url: &str, subject: &str, data: &Value, expected| {
        let request = json_request("POST", url, subject, &data.to_string());
        assert_eq!(
            fixture.app().oneshot(request).await.unwrap().status(),
            expected,
            "{subject} {url}"
        );
    };
    let lead = format!("{LEAD}/permission");
    let worker = format!("{base}/permission");
    let decide = |instance: &Value, answer: Value| json!({"instance":instance, "answer":answer});
    let allow = decide(first, json!({"Selected":0}));
    let invalid = decide(first, json!({"Selected":1}));
    post(
        &worker.replace(&generation.to_string(), &uuid::Uuid::new_v4().to_string()),
        "alice",
        &allow,
        StatusCode::CONFLICT,
    )
    .await;
    post(&lead, "bob", &allow, StatusCode::NOT_FOUND).await;
    post(&lead, "alice", &invalid, StatusCode::UNPROCESSABLE_ENTITY).await;
    let mut stream = fixture.events("alice", &base).await;
    assert_eq!(
        json_field(&event(&mut stream).await.1, "/permissions/0"),
        request
    );
    let message = json!({"text":":approve 100 yes"});
    let send = format!("{LEAD}/message");
    post(&send, "alice", &message, StatusCode::OK).await;
    post(&lead, "alice", &allow, StatusCode::OK).await;
    let pending = loop {
        let (name, data) = event(&mut stream).await;
        if name == "permissions" && data.get(2).is_some() {
            break data;
        }
    };
    let cards = array::<_, 3>(pending.as_array().unwrap());
    let by_title = |name: &str| {
        cards
            .iter()
            .find(|p| json_field(p, "/title") == name)
            .unwrap()
    };
    let [other, reused, sibling] = ["Other tool", "Allow fixture", "Sibling"].map(by_title);
    assert_eq!(json_field(other, "/options/1/name"), "Accept");
    let selected = navigation::push_sessions().unwrap();
    let meta = dir.join("meta.json");
    let original = fs::read(&meta).unwrap();
    replace_generation(&dir, "active");
    assert!(push::poll(observer, || Ok(selected)).unwrap().is_empty());
    atomic_write(meta, original).unwrap();
    let changes = push::poll(observer, navigation::push_sessions).unwrap();
    assert_eq!(changes.len(), 3);
    assert!(
        changes
            .iter()
            .all(|n| n.session.id == format!("project/session/{generation}"))
    );
    post(&lead, "alice", &allow, StatusCode::CONFLICT).await;
    let cancel = |request: &Value| decide(json_field(request, "/instance"), json!("Cancelled"));
    post(&worker, "alice", &cancel(sibling), StatusCode::OK).await;
    let select = decide(json_field(other, "/instance"), json!({"Selected":1}));
    post(&worker, "alice", &select, StatusCode::OK).await;
    let cancel = cancel(reused);
    post(&worker, "alice", &cancel, StatusCode::OK).await;
    for (mut events, operator) in [(stream, true), (reader, false)] {
        let (mut cleared, mut declined) = (!operator, false);
        while !cleared || !declined {
            let (name, data) = event(&mut events).await;
            assert!(operator || name != "permissions");
            cleared |= name == "permissions" && data == json!([]);
            declined |= data.get("text") == Some(&json!("peer declined"));
        }
    }
    finish();
    post(&worker, "alice", &cancel, StatusCode::CONFLICT).await;
}
