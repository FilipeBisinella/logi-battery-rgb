//! Single-instance local IPC channel for showing/hiding the tray icon and
//! controlling an already-running instance.
//!
//! - macOS / Unix: Unix domain socket (`control.sock` in `app_data_dir()`).
//! - Windows: Win32 Named Pipe (`\\.\pipe\logi-battery-rgb-<user>`).
//!
//! Strictly local (zero network sockets).

use anyhow::Result;
use tokio::sync::mpsc;

/// Control command sent from a second launch or CLI flag to the running daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlCommand {
    /// Make the tray / menu bar icon visible.
    ShowTray,
    /// Hide the tray / menu bar icon while keeping RGB control running.
    HideTray,
    /// Toggle tray icon visibility.
    ToggleTray,
    /// Ask the running daemon to shut down cleanly.
    Quit,
}

impl ControlCommand {
    const fn as_wire(self) -> &'static str {
        match self {
            Self::ShowTray => "show\n",
            Self::HideTray => "hide\n",
            Self::ToggleTray => "toggle\n",
            Self::Quit => "quit\n",
        }
    }

    fn from_wire(line: &str) -> Option<Self> {
        match line.trim() {
            "show" => Some(Self::ShowTray),
            "hide" => Some(Self::HideTray),
            "toggle" => Some(Self::ToggleTray),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

/// Try sending `cmd` to an already-running instance. Returns `Ok(true)` if an
/// existing instance acknowledged the command, or `Ok(false)` if none is listening.
pub async fn send_command(cmd: ControlCommand) -> Result<bool> {
    platform::send_command(cmd).await
}

/// Start listening for local control commands, forwarding them on `tx`.
/// Returns a guard that cleans up the socket path on drop (Unix).
pub fn start_server(tx: mpsc::UnboundedSender<ControlCommand>) -> Result<ServerGuard> {
    platform::start_server(tx)
}

#[cfg(unix)]
mod platform {
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use anyhow::{Context, Result};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::mpsc;
    use tracing::{debug, warn};

    use super::ControlCommand;
    use crate::config::control_socket_path;

    pub struct ServerGuard {
        path: PathBuf,
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    pub async fn send_command(cmd: ControlCommand) -> Result<bool> {
        let path = control_socket_path();
        if !path.exists() {
            return Ok(false);
        }
        let Ok(Ok(mut stream)) =
            tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(&path)).await
        else {
            return Ok(false);
        };
        if stream.write_all(cmd.as_wire().as_bytes()).await.is_err() {
            return Ok(false);
        }
        let _ = stream.flush().await;
        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        let read_ok =
            tokio::time::timeout(Duration::from_millis(500), reader.read_line(&mut reply))
                .await
                .is_ok_and(|r| r.is_ok());
        Ok(read_ok && reply.trim() == "ok")
    }

    pub fn start_server(tx: mpsc::UnboundedSender<ControlCommand>) -> Result<ServerGuard> {
        let path = control_socket_path();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("create IPC dir {}", parent.display()))?;
        }
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("bind control socket {}", path.display()))?;

        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let (read_half, mut write_half) = stream.into_split();
                            let mut reader = BufReader::new(read_half);
                            let mut line = String::new();
                            if reader.read_line(&mut line).await.is_ok()
                                && let Some(cmd) = ControlCommand::from_wire(&line)
                            {
                                debug!(?cmd, "received local IPC command");
                                let _ = tx.send(cmd);
                                let _ = write_half.write_all(b"ok\n").await;
                            }
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "control socket accept failed");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        });

        Ok(ServerGuard { path })
    }
}

#[cfg(windows)]
mod platform {
    use std::time::Duration;

    use anyhow::Result;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
    use tokio::sync::mpsc;
    use tracing::{debug, warn};

    use super::ControlCommand;

    pub struct ServerGuard;

    fn pipe_name() -> String {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_owned());
        let safe_user: String = user
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        format!(r"\\.\pipe\logi-battery-rgb-{safe_user}")
    }

    pub async fn send_command(cmd: ControlCommand) -> Result<bool> {
        const ERROR_PIPE_BUSY: i32 = 231;
        let name = pipe_name();
        let mut client = None;
        for attempt in 0..5 {
            match ClientOptions::new().open(&name) {
                Ok(c) => {
                    client = Some(c);
                    break;
                }
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < 4 => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(_) => return Ok(false),
            }
        }
        let Some(mut client) = client else {
            return Ok(false);
        };
        if client.write_all(cmd.as_wire().as_bytes()).await.is_err() {
            return Ok(false);
        }
        let _ = client.flush().await;
        let mut reader = BufReader::new(client);
        let mut reply = String::new();
        let read_ok =
            tokio::time::timeout(Duration::from_millis(500), reader.read_line(&mut reply))
                .await
                .is_ok_and(|r| r.is_ok());
        Ok(read_ok && reply.trim() == "ok")
    }

    pub fn start_server(tx: mpsc::UnboundedSender<ControlCommand>) -> Result<ServerGuard> {
        let name = pipe_name();
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)?;

        tokio::spawn(async move {
            loop {
                if let Err(err) = server.connect().await {
                    warn!(error = %err, "named pipe connect failed");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                let connected = server;
                server = match ServerOptions::new().create(&name) {
                    Ok(next) => next,
                    Err(err) => {
                        warn!(error = %err, "named pipe recreate failed");
                        return;
                    }
                };
                let tx = tx.clone();
                tokio::spawn(async move {
                    let (read_half, mut write_half) = tokio::io::split(connected);
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.is_ok()
                        && let Some(cmd) = ControlCommand::from_wire(&line)
                    {
                        debug!(?cmd, "received local IPC command");
                        let _ = tx.send(cmd);
                        let _ = write_half.write_all(b"ok\n").await;
                    }
                });
            }
        });

        Ok(ServerGuard)
    }
}

pub use platform::ServerGuard;

#[cfg(test)]
mod tests {
    use super::ControlCommand;

    #[test]
    fn wire_roundtrip_parses_all_commands() {
        for cmd in [
            ControlCommand::ShowTray,
            ControlCommand::HideTray,
            ControlCommand::ToggleTray,
            ControlCommand::Quit,
        ] {
            assert_eq!(ControlCommand::from_wire(cmd.as_wire()), Some(cmd));
        }
        assert_eq!(ControlCommand::from_wire("unknown\n"), None);
    }
}
