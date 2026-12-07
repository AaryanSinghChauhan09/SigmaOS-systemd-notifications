//! SigmaOS-systemd-notifications — sd_notify CLI.
//!
//! Commands:
//!   parse <text>        parse a notification datagram
//!   build <kind>        build a notification (ready|status|watchdog|stop|error)
//!   send <kind> [text] send to $NOTIFY_SOCKET
//!   socket              show resolved notify socket
//!   listen              receive datagrams on SIGMAOS_NOTIFY_RECV_SOCKET (test)
//!
//! Env: SIGMAOS_NOTIFY_SOCKET overrides NOTIFY_SOCKET.

use std::os::unix::net::UnixDatagram;
use std::process::ExitCode;
use std::time::Duration;

use systemd_notifications::{is_abstract, notify_socket, send_notification, Notification};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-systemd-notifications: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-systemd-notifications <parse|build|send|socket|listen> ...");
    ExitCode::from(2)
}

fn build(kind: &str, text: Option<&str>) -> Option<Notification> {
    match kind {
        "ready" => Some(Notification::ready()),
        "status" => Some(Notification::status(text.unwrap_or(""))),
        "watchdog" => Some(Notification::watchdog_ping()),
        "watchdog-usec" => Some(Notification {
            watchdog_usec: text.and_then(|t| t.parse().ok()),
            ..Default::default()
        }),
        "stop" => Some(Notification {
            stopping: true,
            ..Default::default()
        }),
        "error" => {
            let mut it = text.unwrap_or("").splitn(2, ':');
            let errno: i32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            let desc = it.next().unwrap_or("error");
            Some(Notification::error(errno, desc))
        }
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "parse" => {
            let text = args.get(1).cloned().unwrap_or_default();
            let n = Notification::parse(&text);
            println!("{n:#?}");
            ExitCode::SUCCESS
        }
        "build" => {
            let Some(kind) = args.get(1).map(String::as_str) else {
                return usage();
            };
            let text = args.get(2).map(String::as_str);
            match build(kind, text) {
                Some(n) => {
                    println!("{}", n.to_datagram());
                    ExitCode::SUCCESS
                }
                None => fail(format!("unknown kind: {kind}")),
            }
        }
        "send" => {
            let Some(kind) = args.get(1).map(String::as_str) else {
                return usage();
            };
            let text = args.get(2).map(String::as_str);
            let Some(n) = build(kind, text) else {
                return fail(format!("unknown kind: {kind}"));
            };
            match send_notification(&n) {
                Ok(()) => {
                    println!("sent {}", n.to_datagram().lines().next().unwrap_or(""));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "socket" => match notify_socket() {
            Some(p) => {
                println!(
                    "{}{}",
                    p.display(),
                    if is_abstract(&p) { " (abstract)" } else { "" }
                );
                ExitCode::SUCCESS
            }
            None => fail("NOTIFY_SOCKET not set"),
        },
        "listen" => {
            let sock = match std::env::var("SIGMAOS_NOTIFY_RECV_SOCKET") {
                Ok(s) => s,
                Err(_) => "/tmp/sigmaos-notify-test.sock".into(),
            };
            let _ = std::fs::remove_file(&sock);
            let rx = match UnixDatagram::bind(&sock) {
                Ok(s) => s,
                Err(e) => return fail(e),
            };
            rx.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut buf = [0u8; 8192];
            match rx.recv(&mut buf) {
                Ok(n) => {
                    let msg = String::from_utf8_lossy(&buf[..n]);
                    println!("{msg}");
                    println!("---\n{:#?}", Notification::parse(&msg));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&sock);
                    fail(e)
                }
            }
        }
        _ => usage(),
    }
}
