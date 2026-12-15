use super::support::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write, pipe};
use std::net::Shutdown;
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

mod lead;

const PEER: &str = r#"#!/usr/bin/env python3
import sys,json,os,time,subprocess
sid='conversation-533';prompt=None;cancelling=False;mode=None
claude='claude-agent-acp' in sys.argv[0];pi='pi-acp' in sys.argv[0]
send=lambda v: print(json.dumps(dict(jsonrpc='2.0',**v)),flush=True)
reply=lambda id,result: send(dict(id=id,result=result))
update=lambda text: send(dict(method='session/update',params=dict(sessionId=sid,update=dict(sessionUpdate='agent_message_chunk',content=dict(type='text',text=text)))))
for line in sys.stdin:
    m=json.loads(line)
    with open('peer.log','a') as f:f.write(json.dumps(m)+'\n')
    method=m.get('method');p=m.get('params',{})
    if method in ['session/new','session/load']:
        assert not p.get('mcpServers',[])
        if not claude and not pi:assert 'mcp_servers' not in json.loads(os.environ['CODEX_CONFIG'])
    if claude and method in ['session/new','session/load']:
        assert p['_meta']['claudeCode']['options']==dict(model='sonnet',effort='high')
        assert p['_meta']['systemPrompt']['append']
        mode='default'
    if method=='initialize':
        assert p['clientCapabilities']['elicitation']==dict(form={})
        if claude:assert not os.environ.get('ANTHROPIC_API_KEY')
        else:assert not os.environ.get('CODEX_API_KEY') and not os.environ.get('OPENAI_API_KEY')
        reply(m['id'],dict(protocolVersion=1,agentCapabilities=(dict(loadSession=True) if pi else dict(loadSession=True,_meta=dict(authStatus={})))))
        if not pi:send(dict(method='_auth/status_update',params=dict(authStatus=dict(kind=('account' if os.environ.get('PEER_AUTH')=='account_then_api' else os.environ.get('PEER_AUTH','account'))))))
    elif method=='session/new':reply(m['id'],dict(sessionId=sid))
    elif method=='session/set_mode':
        assert p['sessionId']==sid and p['modeId']=='bypassPermissions';mode=p['modeId'];reply(m['id'],{})
    elif method=='session/load':
        assert p['sessionId']==sid
        while os.path.exists('hold-load') and not os.path.exists('release-load'):time.sleep(.01)
        update('APPROVED');reply(m['id'],{})
    elif method=='session/prompt':
        assert p['sessionId']==sid
        if claude:assert mode=='bypassPermissions'
        prompt=m['id'];text=p['prompt'][0]['text'];cancelling=False
        if os.environ.get('PEER_AUTH')=='account_then_api':
            update('AUTH_PARTIAL')
            send(dict(method='_auth/status_update',params=dict(authStatus=dict(kind='api_key'))))
        elif text.startswith('# Niles start session'):
            for worker in ('job','read','a','b','late','next','lost','probe'):
                subprocess.run([os.environ['NILES_TEST_BINARY'],'spawn',worker,'--skill','solo','task'],stdout=subprocess.DEVNULL,check=True)
            reply(prompt,dict(stopReason='end_turn'))
        elif text=='approval' or text.startswith('niles: job reported'):
            send(dict(id=100,method='session/request_permission',params=dict(sessionId=sid,toolCall=dict(toolCallId='tool-533',title='x'*1048576 if text=='approval' else 'Owned test command'),options=[dict(optionId='yes',name='Allow once',kind='allow_once') ])))
        elif text=='ordinary':reply(prompt,dict(stopReason='max_tokens'))
        elif text.startswith('niles: '):reply(prompt,dict(stopReason='max_turn_requests'))
        elif text=='request-scoped':
            send(dict(id=105,method='elicitation/create',params=dict(mode='form',requestId=prompt,message='Configure',requestedSchema=dict(type='object',properties={}))))
        elif text=='question':
            send(dict(id=103,method='elicitation/create',params=dict(mode='form',sessionId=sid,message='Choose a color',requestedSchema=dict(type='object',properties=dict(color=dict(type='string',enum=['Blue','Green'])),required=['color']))))
        elif text=='error':send(dict(id=prompt,error=dict(code=-32603,message='peer failed')))
        elif text!='hold':update(text);reply(prompt,dict(stopReason='end_turn'))
    elif method=='session/cancel':
        cancelling=True
        send(dict(id=101,method='session/request_permission',params=dict(sessionId=sid,toolCall=dict(toolCallId='late-533',title='Late approval'),options=[])))
    elif m.get('id')==101:
        assert m['result']['outcome']==dict(outcome='cancelled')
        reply(prompt,dict(stopReason='cancelled'))
    elif m.get('id')==100:
        if m['result']['outcome']==dict(outcome='cancelled'):assert cancelling
        else:
            assert m['result']['outcome']==dict(outcome='selected',optionId='yes')
            send(dict(method='session/update',params=dict(sessionId=sid,update=dict(sessionUpdate='agent_thought_chunk',content=dict(type='text',text='PRIVATE_THOUGHT')))))
            tool=lambda id,event='tool_call_update',**kw:send(dict(method='session/update',params=dict(sessionId=sid,update=dict(sessionUpdate=event,toolCallId=id,**kw))))
            tool('a','tool_call',kind='execute',title='Shell')
            tool('b','tool_call',title='make')
            tool('c','tool_call',kind='execute',title='lint')
            tool('a',title='cargo test')
            tool('b',kind='execute')
            update('~~~\n')
            tool('b',status='completed')
            tool('a',status='failed',rawOutput='private')
            tool('c',status='completed')
            update('hidden\n~~~\nAPP');update('ROVED');reply(prompt,dict(stopReason='end_turn'))
            send(dict(id=102,method='session/request_permission',params=dict(sessionId=sid,toolCall=dict(toolCallId='idle-tool',title='Idle approval'),options=[])))
    elif m.get('id')==103:
        if m['result']['action']=='accept':
            assert m['result']['content']==dict(color='Blue')
            update('BLUE');reply(prompt,dict(stopReason='end_turn'))
            send(dict(id=104,method='elicitation/create',params=dict(mode='form',sessionId=sid,message='Late',requestedSchema=dict(type='object',properties={}))))
        else:assert cancelling and m['result']['action']=='cancel'
    elif m.get('id')==104:assert m['result']['action']=='cancel'
    elif m.get('id')==102:assert m['result']['outcome']==dict(outcome='cancelled')
"#;
struct Running(Child);
impl Running {
    fn spawn(command: &mut Command) -> Self {
        command.stdin(Stdio::piped()).stdout(Stdio::null());
        Self(command.spawn().unwrap())
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        self.0.wait().unwrap();
    }
}
fn wait_until<T>(path: &Path, ready: impl Fn() -> Option<T>) -> T {
    let until = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    loop {
        if let Some(result) = ready() {
            return result;
        }
        assert!(Instant::now() < until, "timed out at {path:?}");
        thread::sleep(Duration::from_millis(10));
    }
}
fn observed(dir: &Path, predicate: impl Fn(&Value) -> bool) {
    let path = dir.join("acp-state.json");
    wait_until(&path, || {
        (path.exists() && predicate(&read_json(&path))).then_some(())
    });
}
fn wait_for_turn(dir: &Path, expected: Value) {
    observed(dir, |s| s.pointer("/turn/state") == Some(&expected));
}
fn fixture(label: &str, family: &str) -> (TestEnv, PathBuf) {
    let spec = if family == "pi" {
        "pi:openai/gpt-6.1-sol:high"
    } else {
        family
    };
    let env = TestEnv::with_manifest(label, spec);
    write_executable(
        &env.bin.join(if family == "codex" {
            "codex-acp"
        } else if family == "pi" {
            "pi-acp"
        } else {
            "claude-agent-acp"
        }),
        PEER,
    );
    if family == "pi" {
        write_executable(
            &env.bin.join("pi"),
            r#"#!/usr/bin/env python3
import json,os,pathlib,sys
failure=os.environ.get('PEER_AUTH')
if failure=='command-failed':sys.stderr.write('native readiness failed');sys.exit(2)
if failure=='malformed':print('not JSON');sys.exit(0)
p=pathlib.Path(os.environ['HOME'])/'.pi/agent/auth.json'
a=json.loads(p.read_text()).get('openai',{}) if p.exists() else {}
print(json.dumps(dict(status='ready' if a else 'not_ready',authType=a.get('type'))))
"#,
        );
    } else {
        fs::remove_file(env.bin.join(family)).unwrap();
    }
    headless_by_default(&env);
    assert_command_success("headless spawn", &env.spawn("solo", &["job", "Task"]));
    let dir = state_dir(&env.root).join("worker/job");
    (env, dir)
}
fn refused_send_preserves_wakes(env: &TestEnv, dir: &Path) {
    let log = fs::read(dir.join("status.log")).unwrap();
    let cursor_path = dir.join("status.cursor");
    let cursor = cursor_path
        .try_exists()
        .unwrap()
        .then(|| fs::read(&cursor_path).unwrap());
    assert!(
        !env.run(&["send", "job", "--checkin", "off", "not sent"])
            .status
            .success()
    );
    assert_eq!(fs::read(dir.join("status.log")).unwrap(), log);
    assert_eq!(
        cursor_path
            .try_exists()
            .unwrap()
            .then(|| fs::read(&cursor_path).unwrap()),
        cursor
    );
}
#[test]
fn headless_permissions_queue_cancel_resume_and_errors_share_the_harness() {
    let (env, dir) = fixture("headless-contract", "claude");
    refused_send_preserves_wakes(&env, &dir);
    let socket_dir = PathBuf::from(format!(
        "/tmp/niles-acp-{}",
        hex::encode(Sha256::digest(dir.to_str().unwrap().as_bytes()))
    ));
    assert!(
        !socket_dir.exists(),
        "failed clients must not create socket directories"
    );
    fs::create_dir(&socket_dir).unwrap();
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let failed = env
        .niles(&env.root, &["acp", dir.to_str().unwrap(), "approval"])
        .output()
        .unwrap();
    assert_failure_contains("unsafe socket", &failed, "unsafe ACP socket directory");
    assert!(
        !fs::read_to_string(env.root.join("peer.log"))
            .unwrap()
            .contains("session/new")
    );
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    // An unsubmitted conversation may not be durable; retry the launch and its
    // assignment, rather than loading it as an already dispatched conversation.
    let mut state: Value =
        serde_json::from_slice(&fs::read(dir.join("acp-state.json")).unwrap()).unwrap();
    *state.get_mut("session").unwrap() = json!("conversation-533");
    *state.get_mut("assignment_submitted").unwrap() = json!(false);
    atomic_write(
        dir.join("acp-state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();

    let mut child = Running::spawn(
        env.niles(&env.root, &["acp", dir.to_str().unwrap(), "approval"])
            .env("ANTHROPIC_API_KEY", "must-not-reach-adapter"),
    );
    wait_for_turn(&dir, json!("RequiresAction"));
    // The state is visible before the wake is appended. An answer from the runner
    // confirms it finished handling the request, and a bad option leaves it pending.
    assert_failure_contains(
        "bad option",
        &env.run(&["approve", "job", "100", "wrong"]),
        "unknown permission option",
    );
    assert!(stdout_of(&env.run(&["workers"])).contains("needs_attention"));
    assert_eq!(
        fs::read_to_string(dir.join("status.log"))
            .unwrap()
            .matches("attention:")
            .count(),
        1
    );
    let _partial_client = UnixStream::connect(socket_dir.join("rpc")).unwrap();
    let mut stalled = UnixStream::connect(socket_dir.join("rpc")).unwrap();
    stalled.write_all(br#"{"method":"permissions"}"#).unwrap();
    stalled.shutdown(Shutdown::Write).unwrap();
    stalled
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stalled.read_exact(&mut [0]).unwrap();
    let approval_started = Instant::now();
    assert_command_success("approval", &env.run(&["approve", "job", "100", "yes"]));
    observed(&dir, |state| {
        state.pointer("/turn/state/Idle") == Some(&json!("EndTurn"))
            && fs::read_to_string(env.root.join("peer.log"))
                .unwrap()
                .lines()
                .any(|line| {
                    let message: Value = serde_json::from_str(line).unwrap();
                    message.get("id") == Some(&json!(102))
                        && message.pointer("/result/outcome/outcome") == Some(&json!("cancelled"))
                })
    });
    assert!(
        approval_started.elapsed() < Duration::from_secs(5),
        "a partial socket client stalled approval"
    );
    drop(stalled);
    let turns: Vec<_> = fs::read_to_string(dir.join("transcript.jsonl"))
        .unwrap()
        .lines()
        .map(|line| {
            let turn: Value = serde_json::from_str(line).unwrap();
            json!([json_field(&turn, "/role"), json_field(&turn, "/content")])
        })
        .collect();
    assert_eq!(
        turns,
        [
            json!(["user",{"type":"text","text":"approval"}]),
            json!(["assistant",{"type":"tool_use","name":"Shell","input":null}]),
            json!(["assistant",{"type":"tool_use","name":"make","input":null}]),
            json!(["assistant",{"type":"tool_use","name":"lint","input":null}]),
            json!(["assistant",{"type":"command_outcome","title":"make","failed":false}]),
            json!(["assistant",{"type":"command_outcome","title":"cargo test","failed":true}]),
            json!(["assistant",{"type":"command_outcome","title":"lint","failed":false}]),
            json!(["assistant",{"type":"text","text":"~~~\nhidden\n~~~\nAPPROVED"}]),
        ]
    );
    for answer in [true, false] {
        assert_command_success(
            "question",
            &env.run(&["send", "job", "--checkin", "off", "question"]),
        );
        wait_for_turn(&dir, json!("RequiresAction"));
        if answer {
            writeln!(
                child.0.stdin.as_mut().unwrap(),
                ":answer 103 {{\"action\":\"accept\",\"content\":{{\"color\":\"Blue\"}}}}"
            )
            .unwrap();
            wait_for_turn(&dir, json!({"Idle": "EndTurn"}));
            assert!(stdout_of(&env.run(&["peek", "job"])).contains("BLUE"));
        } else {
            assert_command_success("cancel question", &env.run(&["cancel", "job"]));
            wait_for_turn(&dir, json!({"Idle": "Cancelled"}));
        }
    }
    assert_command_success(
        "pending turn",
        &env.run(&["send", "job", "--checkin", "off", "approval"]),
    );
    wait_for_turn(&dir, json!("RequiresAction"));
    assert_command_success("cancel permission", &env.run(&["cancel", "job"]));
    wait_for_turn(&dir, json!({"Idle": "Cancelled"}));
    assert_command_success(
        "send",
        &env.run(&["send", "job", "--checkin", "off", "hold"]),
    );
    wait_for_turn(&dir, json!("Running"));
    let queued = env.run(&["send", "job", "--checkin", "off", "queued"]);
    assert_command_success("queue", &queued);
    assert!(stderr_of(&queued).contains("queued:"));
    // Once queued, the check-in must survive failure to print the confirmation.
    let (_, writer) = pipe().unwrap();
    let mut send = env.niles(&env.root, &["send", "job", "queued"]);
    assert!(!send.stderr(writer).status().unwrap().success());
    assert!(dir.join("checkin").exists());
    assert_command_success("cancel", &env.run(&["cancel", "job"]));
    wait_for_turn(&dir, json!({"Idle": "Cancelled"}));
    assert_command_success("resume", &env.run(&["resume", "job"]));
    let peek = env.run(&["peek", "job", "--lines", "0"]);
    assert_command_success("peek", &peek);
    assert_eq!(
        stdout_of(&peek).matches("APPROVED").count(),
        1,
        "resume must not duplicate replayed history"
    );
    assert_command_success(
        "error turn",
        &env.run(&["send", "job", "--checkin", "off", "error"]),
    );
    observed(&dir, |s| {
        s.pointer("/turn/state/Idle/Error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("peer failed"))
    });
    drop(child);
    let _resumed = Running::spawn(&mut env.niles(
        &env.root,
        &["acp", dir.to_str().unwrap(), "must-not-repeat-original"],
    ));
    wait_for_turn(&dir, json!({"Idle": "EndTurn"}));
    let calls = fs::read_to_string(env.root.join("peer.log")).unwrap();
    assert_eq!(calls.matches("session/new").count(), 1);
    assert_eq!(calls.matches("session/load").count(), 2);
    assert!(
        !calls.contains("\"text\": \"queued\""),
        "cancel must discard queued input before submitting it"
    );
    assert!(
        !calls.contains("must-not-repeat-original"),
        "restart must load without resubmitting the initial assignment"
    );
    atomic_write(env.root.join("hold-load"), "").unwrap();
    let mut resume = env
        .niles(&env.root, &["resume", "job"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    while resume.try_wait().unwrap().is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    atomic_write(env.root.join("release-load"), "").unwrap();
    assert_failure_contains(
        "unanswered load is bounded",
        &resume.wait_with_output().unwrap(),
        "reply not confirmed (10s deadline); operation may still be pending",
    );
    assert_command_success(
        "request-scoped form",
        &env.run(&["send", "job", "--checkin", "off", "request-scoped"]),
    );
    observed(&dir, |s| {
        s.pointer("/turn/state/Idle/Error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| {
                message.contains("request-scoped form elicitation is not supported")
            })
    });
}
#[test]
fn headless_rejects_an_authentication_identity_that_disagrees_with_billing() {
    for (family, identity) in [
        ("codex", "api_key"),
        ("claude", "account_then_api"),
        ("pi", "missing"),
        ("pi", "api_key"),
        ("pi", "command-failed"),
        ("pi", "malformed"),
        ("pi", "binary-missing"),
    ] {
        let (env, dir) = fixture("headless-billing", family);
        if family == "pi" && identity == "api_key" {
            let auth = env.home.join(".pi/agent/auth.json");
            fs::create_dir_all(auth.parent().unwrap()).unwrap();
            atomic_write(auth, r#"{"openai":{"type":"api_key","key":"fixture"}}"#).unwrap();
        }
        if identity == "binary-missing" {
            fs::remove_file(env.bin.join("pi")).unwrap();
        }
        let mut child = env
            .niles(&env.root, &["acp", dir.to_str().unwrap(), "must not run"])
            .env("PEER_AUTH", identity)
            .env(
                "PATH",
                if identity == "binary-missing" {
                    format!("{}:/usr/bin:/bin", env.bin.display())
                } else {
                    path_with_bin(&env.bin)
                },
            )
            .env("CODEX_API_KEY", "must-not-reach-codex")
            .env("OPENAI_API_KEY", "must-not-reach-codex")
            .env("ANTHROPIC_API_KEY", "must-not-reach-claude")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _input = child.stdin.take();
        let output = child.wait_with_output().unwrap();
        let error = if family == "pi" {
            "pi requires its own openai ChatGPT login"
        } else {
            "not the declared subscription"
        };
        assert_failure_contains("auth mismatch", &output, error);
        if identity == "command-failed" {
            assert_failure_contains("native stderr", &output, "native readiness failed");
        }
        if identity == "account_then_api" {
            assert!(
                fs::read_to_string(dir.join("transcript.jsonl"))
                    .unwrap()
                    .contains("AUTH_PARTIAL")
            );
        }
        if family == "codex" {
            assert!(
                !fs::read_to_string(env.root.join("peer.log"))
                    .unwrap()
                    .contains("session/new")
            );
        }
    }
}
