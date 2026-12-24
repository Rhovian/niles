use crate::common::{TestEnv, atomic_write, state_dir_at, write_executable};
use crate::pty::Pty;
use std::{
    fs,
    path::PathBuf,
    process::Output,
    time::{Duration, Instant},
};

pub(super) fn environment() -> TestEnv {
    let mut env = TestEnv::with_tmux(
        "onboard",
        r#"#!/bin/sh
[ "$1" != -u ] || shift
printf '%s\n' "$*" >> "$TMUX_LOG"
case "$1" in
has-session) printf "can't find session\n" >&2; exit 1 ;;
display-message) case "$3" in *client_width*) printf '160 45\n' ;; *) printf 'onboard\n' ;; esac ;;
display) case "$*" in *pane_id*) printf '%%0\n' ;; *) printf '/tmp/onboard.sock\n' ;; esac ;;
list-panes) if [ -f "$HOME/view" ]; then printf '1\t%%2\t/dev/tty2\n'; fi ;;
split-window) touch "$HOME/view"; printf '%%2\t/dev/tty2\n' ;;
esac
"#,
    );
    let home = env.root.join("home with space");
    fs::rename(&env.home, &home).unwrap();
    env.home = home;
    write_executable(
        &env.bin.join("git"),
        "#!/bin/sh\necho unexpected import >&2\nexit 91\n",
    );

    env
}
pub(super) fn manifest(env: &TestEnv) -> PathBuf {
    state_dir_at(&env.home, &env.root).join("manifest.yaml")
}
pub(super) fn terminal(
    env: &TestEnv,
    args: &[&str],
    steps: &[(&str, &[u8])],
    mut on_prompt: impl FnMut(usize),
) -> (Output, String) {
    let mut command = env.niles(&env.root, args);
    command
        .env("PATH", format!("{}:/usr/bin:/bin", env.bin.display()))
        .env("VISUAL", "false")
        .env("EDITOR", "false");
    let mut terminal = Pty::start(command, 45, 180, false);
    let deadline = Instant::now().checked_add(Duration::from_secs(90)).unwrap();
    let mut seen = 0;
    // Ratatui 0.30.2 emits cursor moves between words. Each prompt is a unique token.
    for (index, (prompt, keys)) in steps.iter().enumerate() {
        assert!(
            terminal.until(deadline, |output| output
                .get(seen..)
                .unwrap()
                .contains(prompt)),
            "missing prompt {prompt:?}: {:?}",
            terminal.output
        );
        on_prompt(index);
        seen = terminal.output.len();
        terminal.send(keys);
    }
    assert!(!terminal.until(deadline, |_| false));
    terminal.finish()
}

pub(super) fn import_fixture(env: &TestEnv, name: &str, body: &str) {
    atomic_write(env.home.join("skill.md"), body).unwrap();
    fs::create_dir_all(env.home.join("import-skills")).unwrap();
    write_executable(
        &env.bin.join("git"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/git.log"
while [ "$#" -gt 0 ]; do
  case "$1" in
    ls-remote) case "$*" in *' HEAD '*) printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\tHEAD\n'; exit 0 ;; *) exit 91 ;; esac ;;
    init) mkdir .git; exit 0 ;;
    fetch|sparse-checkout) exit 0 ;;
    ls-tree) printf '040000 tree aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\tskills/reviewer\n'; exit 0 ;;
    checkout) mkdir -p skills/reviewer; cp "$HOME/skill.md" skills/reviewer/SKILL.md; cp -R "$HOME/import-skills/." skills/; exit 0 ;;
    *) shift ;;
  esac
done
exit 91
"#.replace("reviewer", name).as_str(),
    );
}
