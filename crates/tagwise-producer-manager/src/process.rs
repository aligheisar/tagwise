use std::io::{Seek, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tagwise_plugin_protocol::{
    MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MAX_STDERR_BYTES, Request, Response, check_size, decode,
    encode, read_bounded,
};

use crate::Error;

pub(super) fn exchange(
    command: &mut Command,
    timeout: Duration,
    request: &Request,
    interrupted: impl Fn() -> bool,
) -> Result<(Response, String), Error> {
    if interrupted() {
        return Err(Error::Cancelled);
    }
    let bytes = encode(request)?;
    check_size(&bytes, "stdin", MAX_REQUEST_BYTES)?;
    // A seekable stdin lets the host enforce the deadline even if the child
    // never reads its request.
    let mut input = tempfile::tempfile()?;
    input.write_all(&bytes)?;
    input.rewind()?;
    command
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            // A concurrent fork may briefly retain a close-on-exec writable
            // descriptor for a newly copied producer binary.
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < timeout.min(Duration::from_millis(100)) =>
            {
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => return Err(error.into()),
        }
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (send, receive) = mpsc::channel();

    let result = (|| {
        let send_stdout = send.clone();
        thread::Builder::new().spawn(move || {
            let _ = send_stdout.send((0, read_bounded(stdout, "stdout", MAX_RESPONSE_BYTES)));
        })?;
        thread::Builder::new().spawn(move || {
            let _ = send.send((1, read_bounded(stderr, "stderr", MAX_STDERR_BYTES)));
        })?;
        let mut streams: [Option<Vec<u8>>; 2] = [None, None];
        let mut status = None;
        loop {
            if interrupted() {
                return Err(Error::Cancelled);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(Error::Timeout(timeout));
            }
            if status.is_none() {
                status = child.try_wait()?;
            }
            if let (Some(status), [Some(_), Some(_)]) = (status, &streams) {
                let [Some(stdout), Some(stderr)] = streams else {
                    unreachable!()
                };
                let stderr = String::from_utf8_lossy(&stderr).into_owned();
                if !status.success() {
                    return Err(Error::Exit { status, stderr });
                }
                return match decode(&stdout)? {
                    Response::Error { message } => Err(Error::Producer(message)),
                    response => Ok((response, stderr)),
                };
            }

            match receive.recv_timeout(remaining.min(Duration::from_millis(5))) {
                Ok((stream, bytes)) => streams[stream] = Some(bytes?),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // After both streams close, the process can still be running.
                    if streams.iter().any(Option::is_none) {
                        return Err(std::io::Error::other("producer output reader stopped").into());
                    }
                    thread::sleep(remaining.min(Duration::from_millis(5)));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
