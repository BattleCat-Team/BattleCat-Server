//! The launcher's instructions on standard input, and the end of the game's process.

use anyhow::Context;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// Lines from standard input; a thread of its own reads them because the read cannot be cancelled.
pub fn stdin_lines() -> UnboundedReceiver<String> {
    let (sender, lines) = unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() { return; }
        }
    });
    lines
}

/// Returns when the process ends, at once if it already has.
pub async fn ended(id: u32) -> anyhow::Result<()> {
    let (sender, done) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || { let _ = sender.send(wait(id)); });
    done.await.context("the wait for the game stopped")?
}

#[cfg(windows)]
fn wait(id: u32) -> anyhow::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: plain Win32 calls; the handle is checked before use and closed once.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, id);
        if process.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) { return Ok(()); }
            return Err(error).context("open the game's process");
        }
        let result = WaitForSingleObject(process, INFINITE);
        CloseHandle(process);
        anyhow::ensure!(result == WAIT_OBJECT_0, "waiting failed");
    }
    Ok(())
}

#[cfg(not(windows))]
fn wait(id: u32) -> anyhow::Result<()> {
    while std::path::Path::new(&format!("/proc/{id}")).exists() { std::thread::sleep(std::time::Duration::from_millis(500)); }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    #[tokio::test]
    async fn a_process_is_watched_until_it_ends() {
        let mut child = std::process::Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1 >nul"]).spawn().unwrap();
        let started = std::time::Instant::now();
        super::ended(child.id()).await.unwrap();
        assert!(started.elapsed() > std::time::Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_some());
    }
}
