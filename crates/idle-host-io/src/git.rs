//! Bounded Git reads shared by native services.

use std::{
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

/// Maximum duration of a complete checkout read, including multiple commands.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum bytes for a single checkout value.
pub const VALUE_LIMIT: u64 = 32 * 1024;
/// Maximum bytes for status, worktree or history listings.
pub const LIST_LIMIT: u64 = 1024 * 1024;

/// Complete stdout and exit status. Some lookup commands use status one for absence.
#[derive(Debug)]
pub struct Output {
    /// Git process exit status.
    pub status: ExitStatus,
    /// Unmodified standard output, including any delimiters.
    pub bytes: Vec<u8>,
}

/// Run a host-selected Git query without ambient Git overrides or interactive input.
/// Dropping the future terminates the child.
/// # Errors
/// Returns an error on launch or I/O failure, timeout or excessive output.
pub async fn run(root: &Path, args: &[&str], maximum: u64) -> io::Result<Output> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
    {
        let _command = command.env_remove(key);
    }
    let _command = command
        .args([
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "log.showSignature=false",
            "-C",
        ])
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    timeout(COMMAND_TIMEOUT, async {
        let mut child = command
            .spawn()
            .map_err(|_error| io::Error::other("Git could not be started on this host."))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Git output is unavailable."))?;
        let mut bytes = Vec::new();
        let _length = stdout
            .take(maximum.saturating_add(1))
            .read_to_end(&mut bytes)
            .await?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > maximum {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Git read reached its output limit; results are unavailable.",
            ));
        }
        Ok(Output {
            status: child.wait().await?,
            bytes,
        })
    })
    .await
    .map_err(|_error| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Git read exceeded its five-second limit.",
        )
    })?
}
