//! Starts the supervisor; closing its stdin stops the services.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const SCRIPTS: [&str; 2] = ["Start-Server.bat", "start_services.bat"];
#[cfg(not(windows))]
const SCRIPTS: [&str; 2] = ["Start-Server.sh", "start_services.sh"];
const OUTPUT_LINES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Stopped,
    Running,
    Stopping,
    Exited(String),
}

pub struct Services {
    child: Option<Child>,
    input: Option<ChildStdin>,
    pub state: State,
    pub output: Arc<Mutex<VecDeque<String>>>,
}

impl Services {
    pub fn new() -> Self {
        Self { child: None, input: None, state: State::Stopped, output: Default::default() }
    }

    pub fn start(&mut self, server: &Path, ctx: &egui::Context) -> Result<(), String> {
        // A package has Start-Server.bat/.sh; a source checkout's server folder has start_services.bat/.sh.
        let script = SCRIPTS.iter().map(|name| server.join(name)).find(|path| path.is_file())
            .ok_or_else(|| format!("no start script in {}", server.display()))?;
        #[cfg(windows)]
        let mut command = {
            let mut command = Command::new("cmd");
            command.arg("/d").arg("/c").arg(&script).creation_flags(CREATE_NO_WINDOW);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = Command::new("sh");
            command.arg(&script);
            command
        };
        let mut child = command.current_dir(server)
            .env("BATTLECAT_NO_PAUSE", "1").env("BATTLECAT_STOP_ON_STDIN_END", "1")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().map_err(|error| format!("{}: {error}", script.display()))?;
        self.output.lock().expect("service output").clear();
        forward(child.stdout.take().expect("piped stdout"), self.output.clone(), ctx.clone());
        forward(child.stderr.take().expect("piped stderr"), self.output.clone(), ctx.clone());
        self.input = child.stdin.take();
        self.child = Some(child);
        self.state = State::Running;
        Ok(())
    }

    pub fn stop(&mut self) {
        if self.input.take().is_some() {
            self.state = State::Stopping;
        }
    }

    pub fn running(&self) -> bool {
        self.child.is_some()
    }

    pub fn poll(&mut self) {
        let Some(child) = &mut self.child else { return };
        if let Ok(Some(status)) = child.try_wait() {
            self.state = if self.state == State::Stopping || status.success() { State::Stopped } else {
                State::Exited(format!("start script ended with {status}"))
            };
            self.child = None;
            self.input = None;
        }
    }
}

fn forward(stream: impl Read + Send + 'static, output: Arc<Mutex<VecDeque<String>>>, ctx: egui::Context) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            let mut lines = output.lock().expect("service output");
            if lines.len() == OUTPUT_LINES {
                lines.pop_front();
            }
            lines.push_back(String::from_utf8_lossy(&line).trim_end().to_owned());
            drop(lines);
            line.clear();
            ctx.request_repaint();
        }
    });
}
