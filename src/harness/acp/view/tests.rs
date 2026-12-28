use super::*;

#[tokio::test]
async fn withdrawal_beats_a_selection_before_the_notification_is_processed() {
    use crate::{
        agents,
        harness::SessionId,
        test_support::{only, temp_dir},
    };
    use futures::{StreamExt, channel::mpsc};
    use sdk::TransportFrame::Single;
    use serde_json::json;
    use std::time::Duration;
    use tokio::time::timeout;

    let (transport, mut peer) = sdk::Channel::duplex();
    let (tx, mut requests) = mpsc::unbounded();
    let client = sdk::Client.v1().on_receive_request(
        async move |request: acp::RequestPermissionRequest, responder, _| {
            tx.unbounded_send((request, responder)).unwrap();
            Ok(())
        },
        sdk::on_receive_request!(),
    );
    let run = client.connect_with(transport, async move |_| {
        let send = |message| {
            let frame = Single(serde_json::from_value(message).unwrap());
            peer.tx.unbounded_send(frame).unwrap();
        };
        send(
            json!({"jsonrpc":"2.0", "id":1, "method":"session/request_permission", "params":{
            "sessionId":"s", "toolCall":{"toolCallId":"cmd"},
            "options":[{"optionId":"yes","name":"Allow","kind":"allow_once"}]}}),
        );
        let (request, responder) = requests.next().await.unwrap();
        let marker = responder.cancellation();
        let dir = temp_dir("withdrawal");
        let profile = agents::profile_for("claude").unwrap().acp.unwrap();
        let mut view = View::open(SessionDir::open(&dir).unwrap(), profile).unwrap();
        view.state.session = Some(SessionId::new("s".into()).unwrap());
        view.permission(request, responder, true).unwrap();
        let instance = only(&view.permissions()).instance.clone();
        send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":1}}));
        marker.cancelled().await;
        let decision = Decision {
            instance,
            answer: PermissionAnswer::Selected(0),
        };
        assert!(matches!(
            view.decide(decision).unwrap(),
            DecisionResult::Stale
        ));
        let expected = json!({"jsonrpc":"2.0","id":1,"result":{"outcome":{"outcome":"cancelled"}}});
        let reply = peer.rx.next().await.unwrap();
        assert!(matches!(reply, Single(msg) if json!(msg) == expected));
        Ok(())
    });
    timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
}

#[test]
fn stale_attention_cannot_change_worker_state_or_wake_the_lead() {
    use crate::{agents, harness::SessionId, test_support};
    use std::fs;
    let project = test_support::temp_test_path("attention");
    let profile = agents::profile_for("claude").unwrap().acp.unwrap();
    let mut view = View::open(SessionDir::fixture(&project), profile).unwrap();
    test_support::replace_generation(&view.dir.path, "active");
    view.state.session = Some(SessionId::new("old".into()).unwrap());
    assert!(view.start("late").is_err());
    assert!(!view.dir.path.join("transcript.jsonl").exists());
    let result = view.attention("late".into());
    assert!(
        fs::read(wake::status_log_path(&view.dir.path))
            .unwrap()
            .is_empty()
    );
    assert!(!view.dir.path.join("acp-state.json").exists());
    test_support::assert_err_contains(result, "Worker selection is stale");
    test_support::remove_workspace(&project).unwrap();
}
