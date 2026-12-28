use super::*;
use crate::mux::{self, Target};
use crate::remote::chat::Control;
use crate::remote::message::{self, Delivery, Sender};
use crate::remote::oidc::tests::web_verifier;
use crate::remote::tests::{self, Fixture};
use crate::store::atomic_write;
use crate::test_support::{array, only, only_mut};
use std::io::{Error, ErrorKind};
use std::mem;
use tokio::time;

#[test]
fn waiting_and_operator_transitions_do_not_replay_history_or_retain_exited_sessions() {
    let fixture = Fixture::new(1);
    let observer = Arc::new(Observer::default());
    let poll = || {
        poll(&observer, || {
            assert!(
                observer.0.try_lock().is_err(),
                "enumeration must exclude prepare"
            );
            Ok(fixture.push_sessions())
        })
        .unwrap()
    };
    let append_user = |text: &str| {
        fixture.append(&format!(
            "{}\n",
            serde_json::json!({"type":"message","message":{"role":"user","content":text}})
        ));
    };
    let (_root, store, subscription) = super::fixture();
    let store = Arc::new(store);
    let (other, _, _) = keyed_subscription("https://fcm.googleapis.com/fcm/send/other");
    for subscription in [&subscription, &other] {
        store
            .save(principal("alice"), subscription.clone(), None)
            .unwrap();
    }
    let devices = store.subscriptions().unwrap();
    let verifier = web_verifier();
    let send = |text: &str, subscription: &Subscription, success: bool| {
        let record = only_mut(&mut fixture.records.lock().unwrap()).clone();
        let mut chat = Chat::lead(&record).unwrap();
        chat.control = Control::Native(Some((mux::backend(), Target::pane("%1").unwrap())));
        let message = serde_json::from_value(
            serde_json::json!({"text": text, "sender_device": DeviceId::from_endpoint(&subscription.0.endpoint)}),
        )
        .unwrap();
        let sender = Sender {
            principal: principal("alice"),
            observer: observer.clone(),
        };
        message::deliver(chat, message, Some(sender), |_, _, text| {
            let mut tracker = observer
                .0
                .try_lock()
                .expect("paste must not hold the observer lock");
            assert_eq!(
                tracker
                    .sessions
                    .get("project:session")
                    .unwrap()
                    .pending
                    .len(),
                1,
                "record before paste"
            );
            if !success {
                anyhow::bail!("paste failed");
            }
            append_user(&text.trim().replace("\r\n", "\n"));
            tracker.observe(
                &Session::from_record(&record),
                Ok(Chat::lead(&record).unwrap().transcript),
            );
            Ok(())
        })
    };
    append_user("history");
    let waiting = poll();
    assert_eq!(only(&waiting).reason, Reason::Waiting);
    assert!(
        devices
            .iter()
            .all(|device| only(&waiting).includes(device, &verifier))
    );
    let device = store::Device {
        principal: principal("without-grant"),
        subscription: subscription.clone(),
        host: None,
    };
    assert!(!only(&waiting).includes(&device, &verifier));
    let reader = store::Device {
        principal: principal("bob"),
        ..device
    };
    let permission = Notification {
        session: only(&waiting).session.clone(),
        reason: Reason::Permission,
        excluded: None,
    };
    assert!(only(&waiting).includes(&reader, &verifier));
    assert!(!permission.includes(&reader, &verifier));
    assert!(
        devices
            .iter()
            .all(|device| permission.includes(device, &verifier))
    );
    assert!(poll().is_empty());
    fixture.append(&tests::message("assistant response"));
    for text in [
        "niles: w1 reported (done) — check workers",
        "niles: no report from w1 — check workers",
        "[Request interrupted by user]",
        "<environment_context>injected</environment_context>",
        "<command-name>/clear</command-name>",
        "<local-command-stdout>output</local-command-stdout>",
        " \n",
    ] {
        append_user(text);
    }
    assert!(poll().is_empty());
    for waiting in [true, false] {
        only_mut(&mut fixture.records.lock().unwrap()).waiting = waiting;
        for sender in [None, Some(&subscription), Some(&other)] {
            if let Some(sender) = sender {
                assert!(matches!(
                    send(" hi\r\nthere \n", sender, true).unwrap(),
                    Delivery::Sent
                ));
            } else {
                append_user("identical text");
            }
            let notifications = poll();

            assert_eq!(only(&notifications).reason, Reason::OperatorMessage);
            for device in &devices {
                assert_eq!(
                    only(&notifications).includes(device, &verifier),
                    sender.map(|s| &s.0.endpoint) != Some(&device.subscription.0.endpoint)
                );
            }
            assert!(poll().is_empty());
        }
    }
    // Multiple devices and terminal input between polls retain independent recipients.
    send("same", &subscription, true).unwrap();
    send("same", &other, true).unwrap();
    append_user("terminal");
    let notifications = poll();
    let [first, second, third] = array(&notifications);
    for (notification, subscription) in [(first, &subscription), (second, &other)] {
        assert_eq!(
            notification.excluded.as_ref().map(|sender| &sender.device),
            Some(&DeviceId::from_endpoint(&subscription.0.endpoint))
        );
    }
    assert!(third.excluded.is_none());
    let mut unregistered = subscription.clone();
    unregistered.0.endpoint = "https://wns.example/unregistered".into();
    assert!(matches!(
        send("unregistered", &unregistered, true).unwrap(),
        Delivery::Sent
    ));
    let notifications = poll();
    assert!(
        devices
            .iter()
            .all(|device| only(&notifications).includes(device, &verifier))
    );
    assert_err_contains(send("failed", &subscription, false), "paste failed");
    assert!(
        observer
            .lock()
            .unwrap()
            .sessions
            .get("project:session")
            .unwrap()
            .pending
            .is_empty()
    );
    append_user("terminal finishes");
    only_mut(&mut fixture.records.lock().unwrap()).waiting = true;
    let notifications = poll();
    assert_eq!(
        notifications.iter().map(|n| n.reason).collect::<Vec<_>>(),
        vec![Reason::OperatorMessage, Reason::Waiting]
    );
    let records = mem::take(&mut *fixture.records.lock().unwrap());
    assert!(poll().is_empty());
    *fixture.records.lock().unwrap() = records;
    assert_eq!(only(&poll()).reason, Reason::Waiting);
}
#[tokio::test]
async fn polling_failure_is_reported_without_any_browser_connection() {
    let sensitive = "private/session-and-prompt";
    let json = serde_json::from_str::<u64>(&format!("\"{sensitive}\"")).unwrap_err();
    let io = Error::new(ErrorKind::PermissionDenied, sensitive);
    for (error, cause) in [
        (anyhow::Error::new(json), "invalid_json"),
        (anyhow::Error::new(io), "permission_denied"),
        (anyhow::anyhow!(sensitive), "other"),
    ] {
        let diagnostic =
            serde_json::to_value(Cause::from_error(&error.context(sensitive))).unwrap();
        assert_eq!(diagnostic, cause);
    }
    let (_root, store, _) = fixture();
    let source: Source = Arc::new(|| anyhow::bail!("catalog failure"));
    assert_err_contains(
        time::timeout(
            Duration::from_secs(3),
            watch(source, Arc::new(store), Arc::default(), web_verifier()),
        )
        .await
        .unwrap(),
        "catalog failure",
    );
    let good = Fixture::new(0);
    let late = Fixture::new(0);
    only_mut(&mut late.records.lock().unwrap()).meta.id = "late".into();
    fs::remove_file(late.root.join("001.jsonl")).unwrap();
    let mut tracker = Tracker::default();
    let records = || {
        [
            good.records.lock().unwrap().clone(),
            late.records.lock().unwrap().clone(),
        ]
        .concat()
    };
    tracker.changes(&records());
    let duplicate = late.root.join("002.jsonl");
    atomic_write(&duplicate, tests::message("duplicate")).unwrap();
    atomic_write(
        late.root.join("001.jsonl"),
        "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"old prompt\"}}\n",
    )
    .unwrap();
    assert!(tracker.changes(&records()).is_empty());
    fs::remove_file(duplicate).unwrap();
    assert!(
        tracker.changes(&records()).is_empty(),
        "late history is a baseline"
    );
    late.append("{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"new\"}}\n");
    assert_eq!(
        only(&tracker.changes(&records())).session.id,
        "project:late"
    );
    for bad in ["not JSON\n", "{\"timestamp\":\"invalid\"}\n"] {
        // A fresh observer proves each failure independently stops only the bad session.
        let mut tracker = Tracker::default();
        tracker.changes(&records());
        late.append(bad);
        assert!(tracker.changes(&records()).is_empty());
        assert!(
            tracker
                .sessions
                .get("project:late")
                .unwrap()
                .follower
                .is_err()
        );
        good.append(
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"new prompt\"}}\n",
        );
        let notifications = tracker.changes(&records());

        assert_eq!(only(&notifications).session.id, "project:session");
        atomic_write(late.root.join("001.jsonl"), "").unwrap();
    }
}
