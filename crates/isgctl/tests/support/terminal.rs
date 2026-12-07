use super::{frame, isgctl, notify, ok, sample_frame, SocketFixture};
use serde_json::json;
use std::ffi::{CStr, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    fn ptsname_r(fd: c_int, name: *mut c_char, len: usize) -> c_int;
    fn setsid() -> c_int;
}

fn terminal_pair() -> (File, File) {
    let master = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap();
    let mut name = [0u8; 256];
    // The descriptor remains owned by master; ptsname_r writes at most name.len() bytes.
    unsafe {
        assert_eq!(grantpt(master.as_raw_fd()), 0);
        assert_eq!(unlockpt(master.as_raw_fd()), 0);
        assert_eq!(
            ptsname_r(master.as_raw_fd(), name.as_mut_ptr().cast(), name.len()),
            0
        );
    }
    let path = OsStr::from_bytes(CStr::from_bytes_until_nul(&name).unwrap().to_bytes());
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    (master, slave)
}

fn stty(slave: &File, args: &[&str]) -> Vec<u8> {
    let out = Command::new("stty")
        .args(args)
        .stdin(slave.try_clone().unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    out.stdout
}

fn wait_for_screen(parts: &Receiver<Vec<u8>>, screen: &mut Vec<u8>, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !String::from_utf8_lossy(screen).contains(needle) {
        screen.extend(
            parts
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| {
                    panic!(
                        "waiting for {needle:?}: {e}: {}",
                        String::from_utf8_lossy(screen)
                    )
                }),
        );
    }
}

#[test]
fn live_pty_restores_cursor_screen_and_termios_after_count_key_signal_and_bad_frame() {
    for finish in ["count", "key", "signal", "bad_frame", "json"] {
        let fixture = SocketFixture::new();
        let (mut master, slave) = terminal_pair();
        stty(&slave, &["rows", "24", "cols", "100"]);
        let original = stty(&slave, &["-g"]);
        let mut cmd = isgctl();
        cmd.env("TERM", "xterm-256color")
            .args(["watch", "--live"])
            .arg("--socket")
            .arg(fixture.dir.join("control.sock"));
        if matches!(finish, "count" | "json") {
            cmd.args(["--count", "1"]);
        }
        if finish == "json" {
            cmd.arg("--json");
        }
        cmd.stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(Stdio::piped());
        // Detach from cargo's own controlling terminal. The tested command uses this PTY's stdio.
        unsafe {
            cmd.pre_exec(|| {
                if setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = cmd.spawn().unwrap();
        drop(cmd);
        let mut reader = master.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        let reading = thread::spawn(move || {
            let mut buffer = [0; 4096];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(buffer[..n].to_owned()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.raw_os_error() == Some(5) => break, // Linux PTY slave closed (EIO).
                    Err(e) => panic!("reading PTY: {e}"),
                }
            }
        });
        let (request, mut socket) = fixture.request();
        assert_eq!(request["method"], "watch");
        ok(&mut socket, json!({"subscribed":true}));
        let mut screen = Vec::new();
        if finish != "json" {
            wait_for_screen(&rx, &mut screen, "Waiting for the first telemetry frame");
            assert_ne!(
                stty(&slave, &["-g"]),
                original,
                "expected interactive raw mode"
            );
        }
        match finish {
            "count" => {
                // A control poll between two socket fragments must not consume half a frame.
                let body = json!({"jsonrpc":"2.0","method":"telemetry","params":sample_frame(9)})
                    .to_string();
                let prefix = (body.len() as u32).to_be_bytes();
                socket.write_all(&prefix[..2]).unwrap();
                thread::sleep(Duration::from_millis(220));
                socket.write_all(&prefix[2..]).unwrap();
                socket.write_all(body.as_bytes()).unwrap();
            }
            "key" => master.write_all(b"q").unwrap(),
            "signal" => {
                assert!(Command::new("kill")
                    .args(["-TERM", &child.id().to_string()])
                    .status()
                    .unwrap()
                    .success());
            }
            "bad_frame" => frame(
                &mut socket,
                &json!({"jsonrpc":"2.0","method":"bad","params":{}}),
            ),
            "json" => notify(&mut socket, sample_frame(9)),
            _ => unreachable!(),
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("watch failed to exit after {finish}");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status.success(),
            finish != "bad_frame",
            "{finish}: {status}"
        );
        assert_eq!(stty(&slave, &["-g"]), original, "termios after {finish}");
        drop(slave);
        drop(master);
        for part in rx {
            screen.extend(part);
        }
        reading.join().unwrap();
        let screen = String::from_utf8(screen).unwrap();
        if finish == "json" {
            assert!(!screen.contains('\x1b'));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(screen.trim()).unwrap(),
                sample_frame(9)
            );
        } else {
            let enter = screen.find("\x1b[?1049h").unwrap();
            let hide = screen.find("\x1b[?25l").unwrap();
            let show = screen.rfind("\x1b[?25h").unwrap();
            let leave = screen.rfind("\x1b[?1049l").unwrap();
            assert!(enter < hide && hide < leave && leave < show, "{finish}");
            if finish == "count" {
                assert!(
                    screen.contains("Frame 9")
                        && screen.contains("6.25 A")
                        && screen.contains("stale")
                );
            }
        }
    }
}
