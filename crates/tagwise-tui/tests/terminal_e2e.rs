#![cfg(unix)]

use std::{
    fs::File,
    io::{Read, Write},
    mem::MaybeUninit,
    os::fd::{AsRawFd, FromRawFd},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn terminal_settings(fd: i32) -> libc::termios {
    let mut settings = MaybeUninit::uninit();
    // The fd belongs to the live pseudo-terminal and tcgetattr initializes settings.
    assert_eq!(unsafe { libc::tcgetattr(fd, settings.as_mut_ptr()) }, 0);
    unsafe { settings.assume_init() }
}

fn exits_cleanly(key: &[u8], data: &std::path::Path) -> Vec<u8> {
    let mut master = -1;
    let mut slave = -1;
    let size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // openpty returns two owned descriptors on success.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        },
        0
    );
    let mut master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    let before = terminal_settings(slave.as_raw_fd());
    let builtins = data.join("builtins");
    std::fs::create_dir(&builtins).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tagwise"))
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .env("TERM", "xterm-256color")
        .env("TAGWISE_DATA_DIR", data)
        .env("TAGWISE_PLUGIN_DIR", data.join("plugins"))
        .env("TAGWISE_BUILTIN_PLUGIN_DIRS", builtins)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    while !String::from_utf8_lossy(&output).contains("\x1b[?25l") {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "application did not draw its welcome screen: {:?}",
                String::from_utf8_lossy(&output)
            );
        }
        let mut poll = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll, 1, remaining.as_millis().min(1000) as i32) };
        assert!(ready >= 0);
        if ready > 0 {
            let mut buffer = [0; 4096];
            match master.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => output.extend_from_slice(&buffer[..n]),
                Err(error) => panic!("failed to read terminal: {error}"),
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!(
                "application exited before drawing: {status}; {:?}",
                String::from_utf8_lossy(&output)
            );
        }
    }
    assert!(String::from_utf8_lossy(&output).contains("\x1b[?25l"));
    master.write_all(key).unwrap();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("application did not exit after keypress");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut poll = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while unsafe { libc::poll(&mut poll, 1, 0) } > 0 && poll.revents & libc::POLLIN != 0 {
        let mut buffer = [0; 4096];
        let count = master.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        output.extend_from_slice(&buffer[..count]);
    }
    assert!(
        output
            .windows(b"\x1b[?1049h".len())
            .any(|w| w == b"\x1b[?1049h"),
        "alternate screen was not entered"
    );
    assert!(
        output
            .windows(b"\x1b[?1049l".len())
            .any(|w| w == b"\x1b[?1049l"),
        "alternate screen was not restored"
    );
    let after = terminal_settings(slave.as_raw_fd());
    assert_eq!(
        before.c_lflag, after.c_lflag,
        "terminal local flags must be restored"
    );
    assert_eq!(
        before.c_iflag, after.c_iflag,
        "terminal input flags must be restored"
    );
    assert_eq!(
        before.c_oflag, after.c_oflag,
        "terminal output flags must be restored"
    );
    assert_eq!(
        before.c_cc, after.c_cc,
        "terminal control characters must be restored"
    );
    output
}

#[test]
fn exits_on_q_and_restores_terminal() {
    exits_cleanly(b"q", tempfile::tempdir().unwrap().path());
}

#[test]
fn exits_on_escape_and_restores_terminal() {
    exits_cleanly(b"\x1b", tempfile::tempdir().unwrap().path());
}

#[test]
fn installs_a_project_and_shows_its_manifest_error() {
    let source = tempfile::tempdir().unwrap();
    let project = source.path().join("bad-plugin");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("Cargo.toml"), "invalid manifest").unwrap();
    let data = tempfile::tempdir().unwrap();
    let keys = format!("i{}\rq", project.display());
    let output = exits_cleanly(keys.as_bytes(), data.path());
    assert!(data.path().join("plugins/bad-plugin/Cargo.toml").is_file());
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("Cargo.toml:1"), "{screen:?}");
}
