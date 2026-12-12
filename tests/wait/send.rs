use super::support::*;
use std::io::{Read, pipe};

#[test]
fn send_advances_the_cursor_so_a_pre_send_line_cannot_satisfy_the_wait_after_it() {
    let lab = Lab::start("niles-send-cursor");
    // More diagnostics than the stderr pipe can hold. The first byte places
    // the sender between the log scan and assignment without a timing guess.
    let backlog = format!("attention: {}\n", "x".repeat(4000)).repeat(128);
    let log = format!("working: starting\ndone: first pass\n{backlog}");
    let dir = receiving_worker(&lab, log.as_bytes());
    atomic_write(dir.join("status.cursor"), "0\n").unwrap();
    let mut send = lab
        .niles(&["send", "auth-fix", "another", "pass", "please"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    send.stderr.as_mut().unwrap().read_exact(&mut [0]).unwrap();
    for name in ["checkin.lock", "status.cursor", "../wait.lock"] {
        let file = fs::File::open(dir.join(name)).unwrap();
        assert!(file.try_lock().is_ok(), "{name} held during diagnostics");
    }
    assert_eq!(
        wake_batch(&lab.wait_now()).wakes,
        "auth-fix done: first pass\n"
    );
    let close = lab.niles(&["close", "auth-fix"]).output().unwrap();
    assert_failure_contains("close during send diagnostics", &close, "is busy");
    append_status(&dir.join("status.log"), b"done: late\n");
    let send = send.wait_with_output().unwrap();
    assert_command_success("send", &send);
    let diagnostics = stderr_of(&send);
    assert_eq!(diagnostics.matches("done: first pass").count(), 1);
    assert!(diagnostics.ends_with("skipped unconsumed wake: done: late\n"));

    assert_drained(&lab.wait_now());
}

#[test]
fn send_exits_copy_mode_and_delivers_the_message_once() {
    let lab = Lab::start("niles-send-copy-mode");
    receiving_worker(&lab, b"");
    let sent = lab
        .niles(&["send", "auth-fix", "prefix\x1b[201~suffix"])
        .output()
        .unwrap();
    assert!(!sent.status.success());
    assert!(!stdout_of(&sent).contains("sent:"));
    assert!(stderr_of(&sent).contains("escape character"));
    assert!(
        fs::read(lab.workspace.join("delivered"))
            .unwrap()
            .is_empty()
    );

    let target = format!("{}:niles-auth-fix", lab.server.session);

    lab.server
        .run(&["set-option", "-w", "-t", &target, "mode-keys", "vi"]);
    lab.server.run(&["copy-mode", "-t", &target]);
    assert_eq!(lab.server.pane_in_mode(&target), "1");

    let send = lab
        .niles(&["send", "auth-fix", "delivered"])
        .output()
        .unwrap();

    assert_command_success("send from copy mode", &send);
    let message = fs::read_to_string(lab.workspace.join("delivered")).unwrap();
    assert_eq!(message, "\x1b[200~delivered\x1b[201~\r");
}

fn receiving_worker(lab: &Lab, status: &[u8]) -> PathBuf {
    let ready = lab.workspace.join("ready");
    // Literal newlines belong to the paste; only the submit key completes the message.
    // Leave paste mode unadvertised: framing must not depend on newer tmux format fields.
    let command = format!(
        "stty -icanon -icrnl; touch {}; perl -e '$/ = \"\\r\"; print scalar <STDIN>' > {}; \
         printf 'complete\\n'; exec sleep 600",
        ready.display(),
        lab.workspace.join("delivered").display()
    );
    lab.server
        .new_window_running("niles-auth-fix", Some(&command));
    wait_for_file(&ready);
    lab.worker("auth-fix", None, status)
}

/// A submit that the pane swallows must fail the send, not be reported as `sent:`. The pane's
/// echo makes the message visible while tmux trims the submitted newline from its capture.
#[test]
fn send_fails_when_the_submit_key_leaves_the_pane_unchanged() {
    let lab = Lab::start("niles-send-swallowed");
    lab.server
        .new_window_running("niles-auth-fix", Some("cat > /dev/null"));
    lab.worker("auth-fix", None, b"");

    let send = lab
        .niles(&["send", "auth-fix", "first", "line", "of", "the", "message"])
        .output()
        .unwrap();

    assert!(
        !send.status.success(),
        "stdout: {}\nstderr: {}",
        stdout_of(&send),
        stderr_of(&send)
    );
    assert!(
        !stdout_of(&send).contains("sent:"),
        "a swallowed submit must not be reported as sent; stdout: {}",
        stdout_of(&send)
    );
    let stderr = stderr_of(&send);
    assert!(
        stderr.contains("submit key did not take"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("niles peek"), "stderr: {stderr}");
}

#[test]
fn multiline_stdin_is_one_complete_bracketed_paste_for_every_family() {
    let lab = Lab::start("niles-send-multiline");
    let body = format!(
        "BEGIN\n{}\nEND",
        "multiline follow-up with Unicode: café 🦀\n".repeat(16)
    );
    for family in ["claude", "codex", "pi"] {
        let dir = receiving_worker(&lab, b"");
        let meta_path = dir.join("meta.json");
        let meta = fs::read_to_string(&meta_path)
            .unwrap()
            .replace("\"agent\": \"codex\"", &format!("\"agent\": \"{family}\""));
        atomic_write(meta_path, meta).unwrap();
        let sent = output_with_stdin(lab.niles(&["send", "auth-fix", "-"]), body.as_bytes());
        assert_command_success(family, &sent);
        assert_eq!(
            fs::read_to_string(lab.workspace.join("delivered")).unwrap(),
            format!("\x1b[200~{body}\x1b[201~\r"),
            "{family}"
        );
        lab.server
            .run(&["kill-window", "-t", "niles:niles-auth-fix"]);
        fs::remove_file(lab.workspace.join("ready")).unwrap();
    }
}

#[test]
fn a_silent_followup_with_checkins_off_still_produces_one_gone_wake() {
    let lab = Lab::start("niles-send-gone-off");
    let done = "done: old\n";
    let dir = receiving_worker(&lab, done.as_bytes());
    let send = || lab.niles(&["send", "auth-fix", "follow up", "--checkin", "off"]);
    let (_, writer) = pipe().unwrap();
    assert!(!send().stderr(writer).status().unwrap().success());
    assert_eq!(fs::read_to_string(dir.join("status.log")).unwrap(), done);
    assert_eq!(wake_batch(&lab.wait_now()).wakes, "auth-fix done: old\n");
    let output = send().output().unwrap();
    assert_command_success("send without checkin", &output);
    assert!(!dir.join("checkin").exists());
    lab.server
        .run(&["kill-window", "-t", "niles:niles-auth-fix"]);
    let output = lab.wait_now();
    assert_command_success("silent followup gone", &output);
    assert!(stdout_of(&output).starts_with("auth-fix gone:"));
    let output = lab
        .niles(&["wait", "--timeout", "0", "--ack", &wake_batch(&output).ack])
        .output()
        .unwrap();
    assert_drained(&output);
}
