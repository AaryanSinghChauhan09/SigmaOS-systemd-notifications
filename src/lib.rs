// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg_attr(not(test), forbid(unsafe_code))]
//! SigmaOS-systemd-notifications: sd_notify(3) protocol implementation.
//!
//! - `NOTIFY_SOCKET` env parsing (`@`-prefixed abstract socket vs path,
//!   `%` specifier expansion for `%t` runtime dir).
//! - Notification datagram build/parse: `READY=1`, `STATUS=`, `MAINPID=`,
//!   `WATCHDOG=1`, `WATCHDOG_USEC=`, `RELOADING=1`, `STOPPING=1`,
//!   `ERRNO=`, `ERRNO_DESCRIPTION=`, `MONOTONIC_USEC=`, `FDSTORE=1`,
//!   `FDNAME=`, `BARRIER=1`, `EXTEND_TIMEOUT_USEC=`, `JOBS=`,
//!   `CREDENTIALS_DIRECTORY=`, `SMACK_PROCESS_LABEL=`, `NOTIFY_SOCKET=`.
//! - AF_UNIX datagram send to the notify socket.
//! - Watchdog keepalive semantics (WATCHDOG=1 within interval).
//!
//! Env: `SIGMAOS_NOTIFY_SOCKET` overrides `NOTIFY_SOCKET`.

use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

/// A parsed sd_notify datagram.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Notification {
    /// READY=1 received (service startup complete).
    pub ready: bool,
    /// STATUS= human-readable status text.
    pub status: Option<String>,
    /// MAINPID= main PID claim.
    pub main_pid: Option<u32>,
    /// WATCHDOG=1 keepalive ping.
    pub watchdog: bool,
    /// WATCHDOG_USEC= interval microseconds.
    pub watchdog_usec: Option<u64>,
    /// RELOADING=1.
    pub reloading: bool,
    /// STOPPING=1 graceful shutdown begun.
    pub stopping: bool,
    /// ERRNO= errno number on failure.
    pub errno: Option<i32>,
    /// ERRNO_DESCRIPTION= text.
    pub errno_description: Option<String>,
    /// MONOTONIC_USEC= timestamp.
    pub monotonic_usec: Option<u64>,
    /// FDSTORE=1 fd-passing request.
    pub fdstore: bool,
    /// BARRIER=1.
    pub barrier: bool,
    /// EXTEND_TIMEOUT_USEC=.
    pub extend_timeout_usec: Option<u64>,
    /// JOBS= job count.
    pub jobs: Option<u32>,
    /// Raw unknown fields preserved.
    pub extra: Vec<(String, String)>,
}

impl Notification {
    /// Parse a datagram body (`KEY=VALUE` newline-separated).
    pub fn parse(text: &str) -> Self {
        let mut n = Notification::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k {
                "READY" => n.ready = v == "1",
                "STATUS" => n.status = Some(v.to_string()),
                "MAINPID" => n.main_pid = v.parse().ok(),
                "WATCHDOG" => n.watchdog = v == "1",
                "WATCHDOG_USEC" => n.watchdog_usec = v.parse().ok(),
                "RELOADING" => n.reloading = v == "1",
                "STOPPING" => n.stopping = v == "1",
                "ERRNO" => n.errno = v.parse().ok(),
                "ERRNO_DESCRIPTION" => n.errno_description = Some(v.to_string()),
                "MONOTONIC_USEC" => n.monotonic_usec = v.parse().ok(),
                "FDSTORE" => n.fdstore = v == "1",
                "BARRIER" => n.barrier = v == "1",
                "EXTEND_TIMEOUT_USEC" => n.extend_timeout_usec = v.parse().ok(),
                "JOBS" => n.jobs = v.parse().ok(),
                _ => n.extra.push((k.to_string(), v.to_string())),
            }
        }
        n
    }

    /// Serialize to datagram format.
    pub fn to_datagram(&self) -> String {
        let mut fields: Vec<String> = Vec::new();
        if self.ready {
            fields.push("READY=1".into());
        }
        if let Some(s) = &self.status {
            fields.push(format!("STATUS={s}"));
        }
        if let Some(p) = self.main_pid {
            fields.push(format!("MAINPID={p}"));
        }
        if self.watchdog {
            fields.push("WATCHDOG=1".into());
        }
        if let Some(u) = self.watchdog_usec {
            fields.push(format!("WATCHDOG_USEC={u}"));
        }
        if self.reloading {
            fields.push("RELOADING=1".into());
        }
        if self.stopping {
            fields.push("STOPPING=1".into());
        }
        if let Some(e) = self.errno {
            fields.push(format!("ERRNO={e}"));
        }
        if let Some(d) = &self.errno_description {
            fields.push(format!("ERRNO_DESCRIPTION={d}"));
        }
        if let Some(u) = self.monotonic_usec {
            fields.push(format!("MONOTONIC_USEC={u}"));
        }
        if self.fdstore {
            fields.push("FDSTORE=1".into());
        }
        if self.barrier {
            fields.push("BARRIER=1".into());
        }
        if let Some(u) = self.extend_timeout_usec {
            fields.push(format!("EXTEND_TIMEOUT_USEC={u}"));
        }
        if let Some(j) = self.jobs {
            fields.push(format!("JOBS={j}"));
        }
        for (k, v) in &self.extra {
            fields.push(format!("{k}={v}"));
        }
        fields.join("\n")
    }

    /// Convenience: ready notification.
    pub fn ready() -> Self {
        Self {
            ready: true,
            ..Default::default()
        }
    }
    /// Watchdog keepalive.
    pub fn watchdog_ping() -> Self {
        Self {
            watchdog: true,
            ..Default::default()
        }
    }
    /// Status update.
    pub fn status(text: impl Into<String>) -> Self {
        Self {
            status: Some(text.into()),
            ..Default::default()
        }
    }
    /// Failure notification.
    pub fn error(errno: i32, desc: impl Into<String>) -> Self {
        Self {
            errno: Some(errno),
            errno_description: Some(desc.into()),
            stopping: true,
            ..Default::default()
        }
    }
}

/// Resolve the notify socket address from env.
///
/// `NOTIFY_SOCKET` (or `SIGMAOS_NOTIFY_SOCKET`) may be:
/// - `@name` → abstract socket `\0name`
/// - `/path` → filesystem socket
/// - `path` with `%t`/`%S`/`%L` specifiers expanded.
pub fn notify_socket() -> Option<PathBuf> {
    let raw = std::env::var("SIGMAOS_NOTIFY_SOCKET")
        .or_else(|_| std::env::var("NOTIFY_SOCKET"))
        .ok()?;
    let expanded = expand_specifiers(&raw);
    if let Some(rest) = expanded.strip_prefix('@') {
        // abstract socket — handled separately by send_notification.
        Some(PathBuf::from(format!("@{rest}")))
    } else {
        Some(PathBuf::from(expanded))
    }
}

/// Whether the socket path denotes an abstract socket.
pub fn is_abstract(path: &Path) -> bool {
    path.to_string_lossy().starts_with('@')
}

/// Expand systemd specifiers in a socket path: `%t` runtime dir,
/// `%S` system state dir, `%L` log dir, `%%` literal.
fn expand_specifiers(s: &str) -> String {
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('t') => out.push_str(&runtime),
                Some('S') => out.push_str("/var/lib"),
                Some('L') => out.push_str("/var/log"),
                Some('%') => out.push('%'),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Send a notification datagram. Returns Ok(()) if sent, Err if no
/// socket configured or send failed.
pub fn send_notification(n: &Notification) -> io::Result<()> {
    let Some(path) = notify_socket() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "NOTIFY_SOCKET not set",
        ));
    };
    send_to(&path, &n.to_datagram())
}

/// Send raw datagram text to a socket path (`@` = abstract).
pub fn send_to(path: &Path, text: &str) -> io::Result<()> {
    let datagram = text.as_bytes();
    if is_abstract(path) {
        // Abstract sockets need a raw sockaddr_un; std's UnixDatagram
        // only accepts filesystem paths without unsafe. NOTIFY_SOCKET
        // in practice points at /run/systemd/notify.
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "abstract notify sockets not supported (need filesystem socket)",
        ));
    }
    let sock = UnixDatagram::unbound()?;
    sock.send_to(datagram, path)?;
    Ok(())
}

/// Watchdog helper: sends WATCHDOG=1 every `interval` until `stop` is set.
/// Caller manages the loop; this returns the datagram to send.
pub fn watchdog_datagram(interval_usec: u64) -> String {
    Notification {
        watchdog: true,
        watchdog_usec: Some(interval_usec),
        ..Default::default()
    }
    .to_datagram()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn parse_ready_status() {
        let n = Notification::parse("READY=1\nSTATUS=Started foo.service\nMAINPID=1234\n");
        assert!(n.ready);
        assert_eq!(n.status.as_deref(), Some("Started foo.service"));
        assert_eq!(n.main_pid, Some(1234));
    }

    #[test]
    fn parse_watchdog_stop_errno() {
        let n = Notification::parse(
            "WATCHDOG=1\nSTOPPING=1\nERRNO=2\nERRNO_DESCRIPTION=No such file\n",
        );
        assert!(n.watchdog);
        assert!(n.stopping);
        assert_eq!(n.errno, Some(2));
        assert_eq!(n.errno_description.as_deref(), Some("No such file"));
    }

    #[test]
    fn roundtrip() {
        let n = Notification {
            ready: true,
            status: Some("up".into()),
            main_pid: Some(42),
            watchdog: true,
            watchdog_usec: Some(30000000),
            jobs: Some(2),
            extra: vec![("FOO".into(), "bar".into())],
            ..Default::default()
        };
        let text = n.to_datagram();
        let back = Notification::parse(&text);
        assert_eq!(back, n);
    }

    #[test]
    fn specifier_expansion() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            std::env::set_var("SIGMAOS_NOTIFY_SOCKET", "%t/systemd/notify");
            std::env::set_var("XDG_RUNTIME_DIR", "/run/user/1000");
        }
        let p = notify_socket().unwrap();
        assert_eq!(p.to_string_lossy(), "/run/user/1000/systemd/notify");
        unsafe {
            std::env::remove_var("SIGMAOS_NOTIFY_SOCKET");
        }
    }

    #[test]
    fn abstract_socket_detected() {
        unsafe { std::env::set_var("SIGMAOS_NOTIFY_SOCKET", "@sigmaos-notify") };
        let p = notify_socket().unwrap();
        assert!(is_abstract(&p));
        unsafe { std::env::remove_var("SIGMAOS_NOTIFY_SOCKET") };
    }

    #[test]
    fn send_to_filesystem_socket() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("sdnotify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("notify.sock");
        // Bind a receiver.
        let rx = UnixDatagram::bind(&sock_path).unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        send_to(&sock_path, "READY=1\nSTATUS=test\n").unwrap();
        let mut buf = [0u8; 256];
        let n = rx.recv(&mut buf).unwrap();
        let msg = String::from_utf8_lossy(&buf[..n]);
        assert!(msg.contains("READY=1"));
        assert!(msg.contains("STATUS=test"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
