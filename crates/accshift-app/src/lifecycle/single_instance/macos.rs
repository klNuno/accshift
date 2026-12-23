//! macOS: a Unix socket in `/tmp`, served by a plain thread.

use super::{macos_socket_path, Notify, PlatformLaunch};
use std::io::{BufWriter, ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

/// How long a release waits for the launches already in line. They only have
/// to be read: a longer wait means one of them hangs.
const SERVE_WAIT: Duration = Duration::from_secs(1);

/// The socket. Dropping it frees the name, then lets the thread serve the
/// launches already in line: a second launch exits once its arguments are in
/// the socket, whether the thread has read them or not.
pub struct Guard {
    socket: PathBuf,
    thread: Option<AcceptThread>,
}

struct AcceptThread {
    closing: Arc<AtomicBool>,
    /// Disconnects when the thread ends.
    ended: Receiver<()>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Renamed first: no launch finds the name any more, so the empty
        // connection below comes last.
        let closing = self.socket.with_extension("closing");
        if std::fs::rename(&self.socket, &closing).is_err() {
            return;
        }
        if let Some(thread) = &self.thread {
            thread.closing.store(true, Ordering::SeqCst);
            if UnixStream::connect(&closing).is_ok() {
                let _ = thread.ended.recv_timeout(SERVE_WAIT);
            }
        }
        let _ = std::fs::remove_file(&closing);
    }
}

/// Serves the socket, or forwards the launch to the instance serving it.
pub(super) fn acquire(
    identifier: &str,
    args: &[String],
    cwd: &str,
    notify: Notify,
) -> PlatformLaunch {
    let socket = macos_socket_path(identifier);
    match notify_singleton(&socket, args, cwd) {
        Ok(()) => PlatformLaunch::Forwarded,
        Err(error) => match error.kind() {
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => {
                let _ = std::fs::remove_file(&socket);
                let thread = listen_for_other_instances(&socket, notify);
                PlatformLaunch::Primary(Guard { socket, thread })
            }
            _ => PlatformLaunch::Alone(None),
        },
    }
}

/// Sends a launch: `cwd`, two NULs, the arguments joined by NUL.
fn notify_singleton(socket: &Path, args: &[String], cwd: &str) -> std::io::Result<()> {
    let stream = UnixStream::connect(socket)?;
    let mut writer = BufWriter::new(&stream);
    writer.write_all(cwd.as_bytes())?;
    writer.write_all(b"\0\0")?;
    writer.write_all(args.join("\0").as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// The socket is bound before `acquire` returns, so
/// a launch right after this one reaches it; only the accepts run on the
/// thread.
fn listen_for_other_instances(socket: &Path, notify: Notify) -> Option<AcceptThread> {
    let listener = UnixListener::bind(socket).ok()?;
    let closing = Arc::new(AtomicBool::new(false));
    let last = Arc::clone(&closing);
    let (ends, ended) = channel::<()>();
    std::thread::Builder::new()
        .name("accshift-single-instance".into())
        .spawn(move || {
            let _ends = ends;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut text = String::new();
                let read = stream.read_to_string(&mut text);
                if text.is_empty() && last.load(Ordering::SeqCst) {
                    return;
                }
                if read.is_ok() {
                    let (cwd, args) = text.split_once("\0\0").unwrap_or_default();
                    let args: Vec<String> = args.split('\0').map(String::from).collect();
                    notify.deliver(args, cwd.to_string());
                }
            }
        })
        .ok()?;
    Some(AcceptThread { closing, ended })
}
