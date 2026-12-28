use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

struct FixturePane {
    name: String,
    session: String,
    window: String,
    project: PathBuf,
    terminal: String,
    ticket: Option<PathBuf>,
}

pub struct HerdrFixture {
    socket: PathBuf,
    panes: Arc<Mutex<Vec<FixturePane>>>,
    closed: Arc<Mutex<Vec<String>>>,
    server: Option<JoinHandle<()>>,
}

impl HerdrFixture {
    pub fn new(socket: PathBuf) -> Self {
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let panes = Arc::new(Mutex::new(Vec::<FixturePane>::new()));
        let closed = Arc::new(Mutex::new(Vec::new()));
        let (active, events) = (panes.clone(), closed.clone());
        let server = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                if BufReader::new(&stream).read_line(&mut request).unwrap() == 0 {
                    continue;
                }
                let request: Value = serde_json::from_str(&request).unwrap();
                let id = request.pointer("/params/pane_id").and_then(Value::as_str);
                let mut panes = active.lock().unwrap();
                let result = match request.get("method").and_then(Value::as_str).unwrap() {
                    "test.stop_fixture" => break,
                    "pane.list" => json!({"panes": panes.iter().map(|pane| {
                        json!({"pane_id":pane.name, "terminal_id":pane.terminal, "tab_id":"tab", "workspace_id":"workspace", "focused":true})
                    }).collect::<Vec<_>>() }),
                    "layout.export" => {
                        let pane = panes
                            .iter()
                            .find(|pane| Some(pane.name.as_str()) == id)
                            .unwrap();
                        let source = include_str!("../../src/herdr/layout.rs");
                        let run = source
                            .split_once("const RUN: &str = r#\"")
                            .unwrap()
                            .1
                            .split_once("\"#;")
                            .unwrap()
                            .0;
                        let (role, ticket) = match pane.ticket.as_deref() {
                            Some(path) => ("niles-pane", path),
                            None => ("niles-start", Path::new("-")),
                        };
                        let tag = json!({"session":pane.session, "window":pane.window, "project":pane.project});
                        json!({"layout":{"root":{"type":"pane","pane_id":pane.name,
                            "command":["sh","-c",run,role,tag.to_string(),ticket,"niles","start"]}}})
                    }
                    "pane.process_info" => {
                        assert!(panes.iter().any(|pane| Some(pane.name.as_str()) == id));
                        json!({"process_info":{"shell_pid":1,"foreground_processes":[]}})
                    }
                    "pane.close" => {
                        let id = id.unwrap();
                        panes.retain(|pane| pane.name != id);
                        events.lock().unwrap().push(id.to_owned());
                        json!({"type":"ok"})
                    }
                    method => {
                        writeln!(
                            stream,
                            "{}",
                            json!({"id":"niles","error":{
                                "code":"unexpected", "message":method
                            }})
                        )
                        .unwrap();
                        continue;
                    }
                };
                writeln!(stream, "{}", json!({"id":"niles","result":result})).unwrap();
            }
        });
        Self {
            socket,
            panes,
            closed,
            server: Some(server),
        }
    }

    pub fn add_lead(&self, name: &str, project: &Path) {
        self.add_pane(name, name, "niles", project, None);
    }

    pub fn add_worker(&self, session: &str, id: &str, project: &Path, ticket: Option<PathBuf>) {
        let name = format!("niles-{id}");
        self.add_pane(&name, session, &name, project, ticket);
    }

    fn add_pane(
        &self,
        name: &str,
        session: &str,
        window: &str,
        project: &Path,
        ticket: Option<PathBuf>,
    ) {
        let mut panes = self.panes.lock().unwrap();
        let terminal = if panes.is_empty() {
            "same-terminal"
        } else {
            name
        };
        panes.push(FixturePane {
            name: name.to_owned(),
            session: session.to_owned(),
            window: window.to_owned(),
            project: project.to_owned(),
            terminal: terminal.to_owned(),
            ticket,
        });
    }

    pub fn pane(&self) -> String {
        let digest = hex::encode(Sha256::digest(self.socket.to_str().unwrap().as_bytes()));
        format!("herdr://{digest}/same-terminal")
    }

    pub fn closed(&self) -> Vec<String> {
        self.closed.lock().unwrap().clone()
    }
}

impl Drop for HerdrFixture {
    fn drop(&mut self) {
        if let Ok(mut stream) = UnixStream::connect(&self.socket) {
            writeln!(stream, r#"{{"method":"test.stop_fixture"}}"#).unwrap();
        }
        self.server.take().unwrap().join().unwrap();
        fs::remove_file(&self.socket).unwrap();
    }
}
