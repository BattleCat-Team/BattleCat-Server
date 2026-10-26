//! The server's services, started with the server folder's start script and stopped by
//! closing its input (server/start_services.cjs, XDR_STOP_ON_STDIN_END). Closing the panel
//! therefore stops the services it started, like closing the Start-Server window.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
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
        // A package has Start-Server.bat; a source checkout's server folder has start_services.bat.
        let script = ["Start-Server.bat", "start_services.bat"].iter().map(|name| server.join(name)).find(|path| path.is_file())
            .ok_or_else(|| format!("no start script in {}", server.display()))?;
        let mut child = Command::new("cmd").arg("/d").arg("/c").arg(&script).current_dir(server)
            .env("XDR_NO_PAUSE", "1").env("XDR_STOP_ON_STDIN_END", "1")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW).spawn().map_err(|error| format!("{}: {error}", script.display()))?;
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

    /// Notices that the start script ended.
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
