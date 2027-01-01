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
    run_terminal(key, data, None)
}

fn run_terminal(key: &[u8], data: &std::path::Path, folder: Option<&std::path::Path>) -> Vec<u8> {
    run_terminal_steps(data, folder, &[("\x1b[?25l", key)])
}

#[test]
fn invalid_startup_folder_draws_an_error_notification() {
    let data = tempfile::tempdir().unwrap();
    let folder = data.path().join("missing-library");
    let output = run_terminal_steps(
        data.path(),
        Some(&folder),
        &[("missing-library", b"\x1b[24~\x1b[Zq")],
    );
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("Error · F12 Dismiss"));
    assert!(!output.contains(['╭', '╮', '╰', '╯']));
}

fn run_from_overview(
    data: &std::path::Path,
    folder: &std::path::Path,
    steps: &[(&str, &[u8])],
) -> Vec<u8> {
    let mut startup: Vec<(&str, &[u8])> = vec![("complete", b"\r")];
    startup.extend(steps.iter().map(|(marker, key)| {
        (
            if *marker == "\x1b[?25l" {
                "overview"
            } else {
                *marker
            },
            *key,
        )
    }));
    run_terminal_steps(data, Some(folder), &startup)
}

fn run_terminal_steps(
    data: &std::path::Path,
    folder: Option<&std::path::Path>,
    steps: &[(&str, &[u8])],
) -> Vec<u8> {
    run_terminal_steps_with_timeout(data, folder, steps, Duration::from_secs(10))
}

fn run_terminal_steps_with_timeout(
    data: &std::path::Path,
    folder: Option<&std::path::Path>,
    steps: &[(&str, &[u8])],
    timeout: Duration,
) -> Vec<u8> {
    let mut master = -1;
    let mut slave = -1;
    let size = libc::winsize {
        ws_row: 24,
        ws_col: if folder.is_some() { 120 } else { 80 },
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
    std::fs::create_dir_all(&builtins).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tagwise"))
        .args(folder)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .env("TERM", "xterm-256color")
        .env("TAGWISE_DATA_DIR", data)
        .env("TAGWISE_CONFIG_DIR", data.join("config"))
        .env("XDG_CACHE_HOME", data.join("cache"))
        .env("TAGWISE_PLUGIN_DIR", data.join("plugins"))
        .env("TAGWISE_BUILTIN_PLUGIN_DIRS", builtins)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + timeout;
    let mut output = Vec::new();
    let mut stage_start = 0;
    for &(marker, key) in steps {
        while !String::from_utf8_lossy(&output[stage_start..]).contains(marker) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "application did not draw {marker:?}: {:?}",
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
                    "application exited before drawing {marker:?}: {status}; {:?}",
                    String::from_utf8_lossy(&output)
                );
            }
        }
        assert!(String::from_utf8_lossy(&output[stage_start..]).contains(marker));
        stage_start = output.len();
        master.write_all(key).unwrap();
    }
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
    exits_cleanly(b"\x1b[Zq", tempfile::tempdir().unwrap().path());
}

#[test]
fn exits_on_escape_and_restores_terminal() {
    exits_cleanly(b"\x1b[Z\x1b", tempfile::tempdir().unwrap().path());
}

#[test]
fn wheel_reports_each_move_library_selection_one_row() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let mut conn = tagwise_database::open(data.join("tagwise.sqlite3")).unwrap();
    let mut libraries = tagwise_database::LibraryService::new(&mut conn);
    for name in ["Albums", "Music", "Records"] {
        let root = data.join(name);
        std::fs::create_dir(&root).unwrap();
        libraries.register(name, name, &root, "2026-01-01").unwrap();
    }

    for (start, wheel) in [
        ("Albums", b"\x1b[<65;5;5M\r"),
        ("Records", b"\x1b[<64;5;5M\r"),
    ] {
        libraries.select(start).unwrap();
        let output = run_terminal_steps(data, None, &[("\x1b[?25l", wheel), ("overview", b"q")]);
        let screen = String::from_utf8_lossy(&output);
        assert!(screen.contains("\x1b[?1006h"));
        assert!(screen.contains("\x1b[?1006l"));
        assert_eq!(selected_name(data), "Music");
    }

    libraries.select("Albums").unwrap();
    run_terminal_steps(
        data,
        None,
        &[
            ("\x1b[?25l", b"\x1b[<65;5;5M\x1b[<65;5;5M\r"),
            ("overview", b"q"),
        ],
    );
    assert_eq!(selected_name(data), "Records");
}

#[test]
fn discovers_a_custom_project_and_shows_its_manifest_error() {
    let data = tempfile::tempdir().unwrap();
    let project = data.path().join("plugins/bad-plugin");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("Cargo.toml"), "invalid manifest").unwrap();
    run_terminal_steps(
        data.path(),
        None,
        &[("\x1b[?25l", b"\x1b[Z4"), ("Cargo.toml:1", b"q")],
    );
}

#[test]
fn adds_switches_and_remembers_libraries() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let albums = data.join("Albums");
    let records = data.join("Records");
    std::fs::create_dir(&albums).unwrap();
    std::fs::create_dir(&records).unwrap();

    std::fs::create_dir(data.join("Album demos")).unwrap();
    let keys = format!("{}/", data.display());
    let output = run_terminal_steps(
        data,
        None,
        &[
            ("Add library", keys.as_bytes()),
            ("Records/", b"\x1b[<65;5;5M\r"),
            ("complete", b"q"),
        ],
    );
    assert!(String::from_utf8_lossy(&output).contains("Library selection"));
    assert_eq!(selected_name(data), "Albums");

    let output = run_terminal_steps(data, Some(&records), &[("complete", b"\x1bq")]);
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("Navigate"), "{screen}");
    assert!(screen.contains("Scan complete"), "{screen}");
    assert!(!screen.contains("Library overview"), "{screen}");
    assert_eq!(selected_name(data), "Records");
    let output = run_terminal_steps(data, None, &[("\x1b[?25l", b"k\r"), ("overview", b"q")]);
    assert!(String::from_utf8_lossy(&output).contains("Records"));
    assert_eq!(selected_name(data), "Albums");

    run_terminal_steps(data, Some(&albums), &[("complete", b"q")]);
    let mut conn = tagwise_database::open(data.join("tagwise.sqlite3")).unwrap();
    assert_eq!(
        tagwise_database::LibraryService::new(&mut conn)
            .list()
            .unwrap()
            .len(),
        2
    );
}

fn selected_name(data: &std::path::Path) -> String {
    let mut conn = tagwise_database::open(data.join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .selected()
        .unwrap()
        .unwrap()
        .name
}

#[test]
fn opens_indexed_library_browses_files_and_returns_to_picker() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    let album = root.join("Album");
    std::fs::create_dir_all(&album).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    for name in ["first.mp3", "second.mp3"] {
        std::fs::write(album.join(name), audio).unwrap();
    }
    let mut conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    tagwise_database::synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {})
        .unwrap();
    std::fs::remove_file(album.join("second.mp3")).unwrap();
    drop(conn);

    let output = run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\r"),
            ("Scan complete", b"h"),
            ("▸", b"/"),
            (" Find / ", b"SECOND.MP3"),
            ("second.mp3", b"\r"),
            ("artwork", b"bq"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    for expected in [
        "Scan complete",
        "first.mp3",
        "second.mp3",
        "[missing]",
        "Inspector",
    ] {
        assert!(screen.contains(expected), "missing {expected}: {screen}");
    }
    assert!(
        screen.rfind("selection").unwrap() > screen.find("Scan complete").unwrap(),
        "{screen}"
    );
    assert_eq!(selected_name(data.path()), "Music");
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let files = tagwise_database::indexed_files(&conn, "music").unwrap();
    assert_eq!(files.iter().filter(|file| !file.missing).count(), 1);
    assert!(
        files
            .iter()
            .any(|file| file.path == "Album/second.mp3" && file.missing)
    );

    let output = run_terminal_steps(
        data.path(),
        None,
        &[("\x1b[?25l", b"\r"), ("overview", b"q")],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(!screen.contains("Scan complete"), "{screen}");
}

#[test]
fn space_selects_and_scans_without_opening_overview() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("scanned.mp3"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    drop(conn);

    let output = run_terminal_steps(
        data.path(),
        None,
        &[("Library selection", b" "), ("Scan complete", b"q")],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(!screen.contains("Library overview"), "{screen}");
    assert_eq!(selected_name(data.path()), "Music");
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let files = tagwise_database::indexed_files(&conn, "music").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "scanned.mp3");
}

#[test]
fn scans_audio_and_refreshes_the_overview() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("scanned.mp3"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    std::fs::write(root.join("broken.mp3"), b"not audio").unwrap();
    let output = run_terminal_steps(
        data.path(),
        Some(&root),
        &[("Library selection", b"\r"), ("Scan error:", b"q")],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("[failed]"), "{screen}");
    assert!(screen.contains("scanned.mp3"), "{screen}");
    assert!(screen.contains("indexed"), "{screen}");
    let mut conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let library = tagwise_database::LibraryService::new(&mut conn)
        .selected()
        .unwrap()
        .unwrap();
    let files = tagwise_database::indexed_files(&conn, &library.id).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "scanned.mp3");
    let overview = tagwise_database::overview_file_summaries(&conn, &library.id).unwrap();
    let failed = overview
        .iter()
        .filter(|(file, _)| file.scan_error.is_some())
        .collect::<Vec<_>>();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0.path, "broken.mp3");
}

#[test]
fn can_switch_screens_while_a_library_scan_is_running() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("scanned.mp3"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let db = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&db).unwrap();
    let mut service = tagwise_database::LibraryService::new(&mut conn);
    service
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    service.select("music").unwrap();

    // Keep the scan worker waiting for the write lock while navigating.
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let unlock = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        conn.execute_batch("COMMIT").unwrap();
    });
    let output = run_terminal_steps(
        data.path(),
        None,
        &[
            ("Library selection", b"2"),
            ("No indexed files yet", b"pHvs"),
            ("Cancel scan", b"4"),
            ("Scan complete", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(
        screen.find("Press a to add a producer").unwrap() < screen.find("Scan complete").unwrap(),
        "{screen}",
    );
    unlock.join().unwrap();
    let conn = tagwise_database::open(&db).unwrap();
    let files = tagwise_database::indexed_files(&conn, "music").unwrap();
    assert_eq!(files[0].path, "scanned.mp3");
}

#[test]
fn deleted_library_blocks_exploration_and_keeps_history_access() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let mut conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    drop(conn);
    std::fs::remove_dir(&root).unwrap();
    let output = run_terminal_steps(
        data.path(),
        None,
        &[
            ("[deleted]", b"\r"),
            ("Press H for history", b"H"),
            ("No recorded batches", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("[deleted]"), "{screen}");
    assert!(!screen.contains("Scan complete"), "{screen}");
}

#[test]
fn adds_duplicate_producer_steps_from_an_empty_selection() {
    let data = tempfile::tempdir().unwrap();
    producer_project(
        data.path(),
        "alpha",
        "Alpha Producer",
        serde_json::json!([]),
    );
    let source = data.path().join("plugins/alpha/src/main.rs");
    let program = std::fs::read_to_string(&source).unwrap().replace(
        "fn main() {",
        "fn main() { std::thread::sleep(std::time::Duration::from_secs(1));",
    );
    std::fs::write(source, program).unwrap();
    let output = run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z4"),
            ("Discovering producers", b"1"),
            ("Producer work in progress", b"4"),
            ("Press a to add a producer", b"a"),
            ("Alpha Producer", b"\r"),
            ("1. Alpha Producer", b"a"),
            ("Alpha Producer", b"\r"),
            ("2. Alpha Producer", b","),
            ("Show contextual details", b"\x1b"),
            ("2. Alpha Producer", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("2. Alpha Producer"));
    assert!(!screen.contains("Producer configuration"));
}

#[test]
fn switches_from_tag_summary_to_producers_and_edits_steps() {
    let data = tempfile::tempdir().unwrap();
    let library = data.path().join("music");
    std::fs::create_dir(&library).unwrap();
    for (id, title) in [("alpha", "Alpha Producer"), ("beta", "Beta Producer")] {
        producer_project(data.path(), id, title, serde_json::json!([]));
    }
    run_from_overview(
        data.path(),
        &library,
        &[
            ("overview", b"3"),
            ("Tag Summary · artist", b"4"),
            ("Press a to add a producer", b"a"),
            ("Alpha Producer", b"\r"),
            ("1. Alpha Producer", b"ccG\r"),
            ("1. Beta Producer", b"u"),
            ("Alpha", b"R"),
            ("Beta", b"dd"),
            ("Press a to add a producer", b"q"),
        ],
    );
}

fn producer_project(data: &std::path::Path, id: &str, title: &str, arguments: serde_json::Value) {
    let project = data.join("plugins").join(id);
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("Cargo.toml"),
        format!("[package]\nname = \"{id}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .unwrap();
    let reply = serde_json::json!({
        "protocol_version": 1,
        "payload": {"type": "metadata", "metadata": {
            "id": id, "name": id, "title": title, "description": "Test producer",
            "version": "1", "tags": ["test-category"], "arguments": arguments
        }}
    });
    std::fs::write(
        project.join("src/main.rs"),
        format!(
            "fn main() {{ println!(\"{{}}\", {:?}); }}",
            reply.to_string()
        ),
    )
    .unwrap();
}

#[test]
fn keeps_confirmed_arguments_when_reopening_a_step() {
    let data = tempfile::tempdir().unwrap();
    producer_project(
        data.path(),
        "typed",
        "Typed Producer",
        serde_json::json!([
            {"name":"normalize","description":"Normalize names","required":false,"kind":{"type":"boolean"},"value":{"type":"boolean","value":false}},
            {"name":"limit","description":"Track limit","required":true,"kind":{"type":"integer","min":1,"max":5},"value":null},
            {"name":"mode","description":"Naming mode","required":false,"kind":{"type":"string","choices":["short","long"]},"value":{"type":"string","value":"short"}},
            {"name":"prefix","description":"Text prefix","required":false,"kind":{"type":"string","choices":null},"value":null}
        ]),
    );
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z4"),
            ("Press a to add a producer", b"a"),
            ("test-category", b"\x1b[6~\x1b[6~\x1b[6~\x1b[6~"),
            ("[default]", b"\r j\r9\r"),
            ("constraints", b"\x7f3\rjlj\rMilch\r"),
            ("Milch", b"\rextraq\x1b"),
            ("Reset", b"\x1b"),
            ("1. Typed Producer", b"\r"),
            ("Milch", b"q"),
        ],
    );
}

#[test]
fn redirects_runs_to_missing_required_arguments() {
    let data = tempfile::tempdir().unwrap();
    let library = data.path().join("music");
    std::fs::create_dir(&library).unwrap();
    producer_project(
        data.path(),
        "required-argument",
        "Required Argument Producer",
        serde_json::json!([
            {"name":"optional","description":"Optional text","required":false,"kind":{"type":"string","choices":null},"value":null},
            {"name":"artist","description":"Artist name","required":true,"kind":{"type":"string","choices":null},"value":null}
        ]),
    );
    let output = run_from_overview(
        data.path(),
        &library,
        &[
            ("overview", b"4"),
            ("Press a to add a producer", b"a"),
            ("Required Argument Producer", b"\r"),
            ("artist*", b"\x1b"),
            ("[Missing args]", b"x"),
            ("Required argument", b"\rExample Artist\r\x1b"),
            ("selection", b"q"),
        ],
    );
    assert!(String::from_utf8_lossy(&output).contains(r#"Required argument "artist" is empty"#));
}

#[test]
fn generates_reviews_and_reopens_a_batch_without_changing_audio() {
    use tagwise_core::{OperationKind, ReviewStatus};
    use tagwise_database::{LibraryService, indexed_files, operation_store, synchronize};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    for name in ["first.mp3", "second.mp3"] {
        std::fs::write(root.join(name), audio).unwrap();
    }
    let db = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&db).unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    let files = indexed_files(&conn, "music").unwrap();
    drop(conn);
    producer_project(data.path(), "reviewer", "Reviewer", serde_json::json!([]));
    let source = data.path().join("plugins/reviewer/src/main.rs");
    let describe = std::fs::read_to_string(&source)
        .unwrap()
        .replace("fn main()", "fn describe()");
    let response = serde_json::json!({
        "protocol_version": 1,
        "payload": {"type":"output","output":{"diagnostics":[],"proposals":[
            {"target":{"type":"file","id":files[0].id},"kind":{"type":"rename_file","destination":"proposed.mp3"}},
            {"target":{"type":"file","id":files[1].id},"kind":{"type":"update_tags","tags":{"title":["Proposed Title"]}}}
        ]}}
    });
    let runner = format!(
        r#"
use std::io::Read;
fn main() {{
    let mut request = String::new();
    std::io::stdin().read_to_string(&mut request).unwrap();
    if request.contains("\"describe\"") {{ describe(); }} else {{
        std::thread::sleep(std::time::Duration::from_secs(1));
        println!("{{}}", {:?});
    }}
}}
"#,
        response.to_string()
    );
    std::fs::write(source, describe + &runner).unwrap();

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"4"),
            ("Press a to add a producer", b"a"),
            ("Reviewer", b"\r"),
            ("1. Reviewer", b"x"),
            ("Generating proposals", b"6"),
            ("Proposal run finished", b"5"),
            ("Pending", b"-"),
            ("▸", b"+"),
            ("Pending", b"j"),
            ("proposed.mp3", b"e"),
            ("Destination", b"\r\x1b[3~second.mp3\r"),
            ("Batch 1/1", b" jjr"),
            ("Title", b"q"),
        ],
    );
    let conn = tagwise_database::open(&db).unwrap();
    let ids = operation_store::prepared_batches(&conn, "music").unwrap();
    assert_eq!(ids.len(), 1);
    let batch = operation_store::load(&conn, &ids[0]).unwrap().unwrap();
    assert_eq!(
        batch.operations[0].kind,
        OperationKind::RenameFile {
            destination: "second.mp3".into()
        }
    );
    assert_eq!(batch.operations[0].review, ReviewStatus::Accepted);
    assert_eq!(batch.operations[1].review, ReviewStatus::Rejected);
    assert_eq!(std::fs::read(root.join("first.mp3")).unwrap(), audio);
    assert_eq!(std::fs::read(root.join("second.mp3")).unwrap(), audio);
    assert!(!root.join("proposed.mp3").exists());
    drop(conn);

    let output = run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"5v"),
            ("Rejected", b"j"),
            ("second.mp3", b"e"),
            ("Destination", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("second.mp3"), "{screen}");

    for (count, label, expected) in [
        (2, "Rejected", ReviewStatus::Rejected),
        (3, "Accepted", ReviewStatus::Accepted),
    ] {
        run_from_overview(
            data.path(),
            &root,
            &[
                ("\x1b[?25l", b"\r,"),
                ("Default batch item state", b"Gk\rq"),
            ],
        );
        run_from_overview(
            data.path(),
            &root,
            &[
                ("\x1b[?25l", b"4"),
                ("Press a to add a producer", b"a"),
                ("Reviewer", b"\r"),
                ("1. Reviewer", b"x"),
                (label, b"q"),
            ],
        );
        let conn = tagwise_database::open(&db).unwrap();
        let ids = operation_store::prepared_batches(&conn, "music").unwrap();
        assert_eq!(ids.len(), count);
        let batch = operation_store::load(&conn, &ids[0]).unwrap().unwrap();
        assert_eq!(batch.operations.len(), 2);
        for operation in batch.operations {
            assert_eq!(operation.review, expected);
            assert_eq!(operation.execution, tagwise_core::ExecutionStatus::Pending);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn confirms_and_applies_only_accepted_operations_and_reports_conflict() {
    use tagwise_core::{BatchStatus, ExecutionStatus, OperationBatch, OperationKind, ReviewStatus};
    use tagwise_database::{LibraryService, indexed_files, operation_store, synchronize};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    for name in [
        "apply.mp3",
        "conflict.mp3",
        "pending.mp3",
        "rejected.mp3",
        "tags.mp3",
    ] {
        std::fs::write(root.join(name), audio).unwrap();
    }
    let database = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&database).unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('test','Test','1')",
        [],
    )
    .unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    let files = indexed_files(&conn, "music").unwrap();
    let operations = files
        .iter()
        .zip([
            ("applied.mp3", ReviewStatus::Accepted),
            ("occupied.mp3", ReviewStatus::Accepted),
            ("pending-new.mp3", ReviewStatus::Pending),
            ("rejected-new.mp3", ReviewStatus::Rejected),
            ("tags.mp3", ReviewStatus::Accepted),
        ])
        .map(|(file, (destination, review))| {
            let mut op = tagwise_operations::propose_indexed_file(
                &conn,
                "music",
                &file.id,
                &file.path,
                "test",
                if file.path == "tags.mp3" {
                    OperationKind::UpdateTags {
                        tags: [("title".into(), vec!["Rescanned title".into()])].into(),
                    }
                } else {
                    OperationKind::RenameFile {
                        destination: destination.into(),
                    }
                },
            )
            .unwrap();
            op.review = review;
            op
        })
        .collect();
    let batch = OperationBatch {
        id: "test-apply".into(),
        library_id: "music".into(),
        status: BatchStatus::Prepared,
        operations,
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    drop(conn);
    std::fs::write(root.join("occupied.mp3"), audio).unwrap();

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"5"),
            ("Batch 1/1", b"\r"),
            ("Confirm apply", b"\x1b[19~"),
            ("Workspace assistant", b"\x1b[19~n?"),
            ("Keyboard shortcuts", b"?v"),
            ("Rejected", b"q"),
        ],
    );
    let conn = tagwise_database::open(&database).unwrap();
    assert_eq!(
        operation_store::load(&conn, "test-apply").unwrap(),
        Some(batch)
    );
    assert!(root.join("apply.mp3").exists());
    drop(conn);

    let output = run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"5"),
            ("Batch 1/1", b"\r"),
            ("Confirm apply", b"\r"),
            ("Scan complete", b"\r"),
            ("Folder:", b"6\rjjj"),
            ("exists", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(
        screen.contains("Partially applied") && screen.contains("exists"),
        "{screen}"
    );
    let conn = tagwise_database::open(&database).unwrap();
    let stored = operation_store::load(&conn, "test-apply").unwrap().unwrap();
    assert_eq!(stored.status, BatchStatus::PartiallyApplied);
    assert_eq!(
        stored
            .operations
            .into_iter()
            .map(|op| op.execution)
            .collect::<Vec<_>>(),
        [
            ExecutionStatus::Applied,
            ExecutionStatus::Conflict,
            ExecutionStatus::Pending,
            ExecutionStatus::Pending,
            ExecutionStatus::Applied,
        ]
    );
    assert_eq!(
        operation_store::history(&conn, "test-apply").unwrap().len(),
        3
    );
    let files = indexed_files(&conn, "music").unwrap();
    assert_eq!(files.len(), 6);
    let edited = files.iter().find(|file| file.path == "tags.mp3").unwrap();
    assert_eq!(edited.metadata.tags["title"], ["Rescanned title"]);
    assert!(!root.join("apply.mp3").exists());
    assert_eq!(std::fs::read(root.join("applied.mp3")).unwrap(), audio);
    assert_eq!(std::fs::read(root.join("occupied.mp3")).unwrap(), audio);
    for name in ["conflict.mp3", "pending.mp3", "rejected.mp3"] {
        assert_eq!(std::fs::read(root.join(name)).unwrap(), audio);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn edits_overview_tags_and_undoes_the_save_from_history() {
    use tagwise_core::BatchStatus;
    use tagwise_database::{LibraryService, indexed_files, operation_store, synchronize};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let track = root.join("track.mp3");
    std::fs::write(
        &track,
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let database = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&database).unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    let original_tags = indexed_files(&conn, "music")
        .unwrap()
        .remove(0)
        .metadata
        .tags;

    run_from_overview(
        data.path(),
        &root,
        &[("\x1b[?25l", b"enTitle\r\rDiscarded title\rusq")],
    );
    assert!(
        operation_store::recorded_batches(&conn, "music")
            .unwrap()
            .is_empty()
    );

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"enTitle\r\rOverview title\ruRs"),
            ("Scan complete", b"6"),
            ("Edit tags", b"q"),
        ],
    );
    let batches = operation_store::recorded_batches(&conn, "music").unwrap();
    assert_eq!(batches.len(), 1);
    let (id, _, _) = &batches[0];
    assert_eq!(
        indexed_files(&conn, "music").unwrap()[0].metadata.tags["title"],
        ["Overview title"]
    );

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"6"),
            ("Edit tags", b"\ru"),
            ("Confirm rollback", b"y"),
            ("Reverted 1 operation", b"q"),
        ],
    );
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    assert_eq!(
        indexed_files(&conn, "music").unwrap()[0].metadata.tags,
        original_tags
    );
    assert_eq!(
        operation_store::load(&conn, id).unwrap().unwrap().status,
        BatchStatus::Reverted
    );
}

#[cfg(target_os = "linux")]
#[test]
fn history_leaves_dependent_operation_in_place_until_whole_batch_rollback() {
    use tagwise_core::{BatchStatus, ExecutionStatus, OperationBatch, OperationKind, ReviewStatus};
    use tagwise_database::{LibraryService, indexed_files, operation_store, synchronize};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    for name in ["first.mp3", "second.mp3", "third.mp3"] {
        std::fs::write(root.join(name), audio).unwrap();
    }
    let database = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&database).unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('test','Test','1'), ('dependent','Dependent','1')",
        [],
    )
    .unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    let mut operations: Vec<_> = indexed_files(&conn, "music")
        .unwrap()
        .iter()
        .map(|file| {
            let mut op = tagwise_operations::propose_indexed_file(
                &conn,
                "music",
                &file.id,
                &file.path,
                "test",
                OperationKind::RenameFile {
                    destination: format!("new-{}", file.path),
                },
            )
            .unwrap();
            op.review = ReviewStatus::Accepted;
            op
        })
        .collect();
    let mut dependent = operations[0].clone();
    dependent.id = "dependent-move".into();
    dependent.producer_id = "dependent".into();
    dependent.kind = OperationKind::RenameFile {
        destination: "final-first.mp3".into(),
    };
    operations.push(dependent);
    let mut batch = OperationBatch {
        id: "history-original".into(),
        library_id: "music".into(),
        status: BatchStatus::Prepared,
        operations,
    };
    tagwise_operations::execute_batch(&mut conn, &mut batch, "2026-01-01").unwrap();
    drop(conn);

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"6\r"),
            ("dependent", b"j u"),
            ("Undo the selected operation?", b"y"),
            ("Undo failed", b"u"),
            ("Undo the selected operation?", b"nq"),
        ],
    );
    assert!(!root.join("first.mp3").exists());
    assert_eq!(std::fs::read(root.join("final-first.mp3")).unwrap(), audio);
    assert!(root.join("new-second.mp3").exists());

    let output = run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"6\rjju"),
            ("Undo the selected operation?", b"y"),
            ("Reverted 1 operation", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("PartiallyReverted"));
    assert!(screen.contains("1 reverted"));
    assert!(!root.join("first.mp3").exists());
    assert_eq!(std::fs::read(root.join("new-first.mp3")).unwrap(), audio);
    assert!(!root.join("final-first.mp3").exists());

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"6j\rjjj U"),
            ("Undo applied operations in this batch?", b"y"),
            ("batch history-original", b"q"),
        ],
    );
    assert_eq!(std::fs::read(root.join("second.mp3")).unwrap(), audio);
    assert_eq!(std::fs::read(root.join("third.mp3")).unwrap(), audio);
    assert!(!root.join("new-first.mp3").exists());
    assert!(!root.join("new-second.mp3").exists());
    assert!(!root.join("new-third.mp3").exists());
    let conn = tagwise_database::open(database).unwrap();
    let original = operation_store::load(&conn, "history-original")
        .unwrap()
        .unwrap();
    assert_eq!(original.status, BatchStatus::Reverted);
    assert!(
        original
            .operations
            .iter()
            .all(|op| op.execution == ExecutionStatus::Reverted)
    );
    let sources = operation_store::rollback_sources(&conn, "music").unwrap();
    assert_eq!(sources.len(), 2);
    let mut counts = Vec::new();
    for (rollback_id, original_id) in sources {
        assert_eq!(original_id, "history-original");
        counts.push(
            operation_store::rollback_originals(&conn, &rollback_id)
                .unwrap()
                .len(),
        );
    }
    counts.sort_unstable();
    assert_eq!(counts, [1, 3]);
}

#[test]
fn saves_inspector_preference_and_uses_it_after_restart() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("track.mp3"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    drop(conn);

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b","),
            ("Show contextual details", b" "),
            ("ff", b"q"),
        ],
    );

    let output = run_terminal_steps(data.path(), Some(&root), &[("complete", b"q")]);
    let screen = String::from_utf8_lossy(&output);
    assert!(!screen.contains("Inspector"), "{screen}");
}

#[test]
fn saves_and_reloads_producer_templates_across_sessions() {
    let data = tempfile::tempdir().unwrap();
    for (id, title) in [
        ("split-artist-tags", "Split Artist Tags"),
        ("set-album-artist", "Set Album Artist"),
    ] {
        producer_project(data.path(), id, title, serde_json::json!([]));
    }
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z4"),
            ("Press a to add a producer", b"t"),
            ("Normalize artist tags", b"\r"),
            ("Run steps", b"s"),
            ("Template name:", b"My workflow\r"),
            ("Run steps", b"q"),
        ],
    );
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z4"),
            ("Press a to add a producer", b"t"),
            ("My workflow", b"G\r"),
            ("Run steps", b"u"),
            ("Press a to add a producer", b"q"),
        ],
    );
}

#[test]
fn renames_and_deletes_custom_producer_templates() {
    let data = tempfile::tempdir().unwrap();
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let steps = r#"[{"producer_id":"split-artist-tags","arguments":{}}]"#;
    conn.execute(
        "INSERT INTO settings (key, value_json) VALUES ('producer_template:My workflow', ?1)",
        [steps],
    )
    .unwrap();

    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z4"),
            ("Press a to add a producer", b"t"),
            ("My workflow", b"Gr"),
            ("Template name:", b"\x1b[3~Renamed workflow\r"),
            ("r Rename", b"q"),
        ],
    );
    let saved: (String, String) = conn
        .query_row(
            "SELECT key, value_json FROM settings WHERE key LIKE 'producer_template:%'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        saved,
        ("producer_template:Renamed workflow".into(), steps.into())
    );

    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z4"),
            ("Press a to add a producer", b"t"),
            ("Renamed workflow", b"Gdd"),
            ("Delete template \"Renamed workflow\"?", b"n"),
            ("r Rename", b"dd"),
            ("Delete template \"Renamed workflow\"?", b"y"),
            ("Template deleted", b"q"),
        ],
    );
    let count: usize = conn
        .query_row(
            "SELECT count(*) FROM settings WHERE key LIKE 'producer_template:%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
#[ignore = "requires a running local Ollama daemon and an installed chat model"]
fn local_ai_produces_reviews_branches_and_applies() {
    use tagwise_core::{BatchStatus, ReviewStatus};
    use tagwise_database::{
        LibraryService, indexed_files_for_tags, operation_store, review_store, synchronize,
    };
    let model = std::env::var("TAGWISE_OLLAMA_MODEL").expect("set TAGWISE_OLLAMA_MODEL");
    let endpoint = std::env::var("TAGWISE_OLLAMA_ENDPOINT")
        .unwrap_or_else(|_| tagwise_llm::Config::default().endpoint);
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    let file = root.join("first.mp3");
    std::fs::write(&file, audio).unwrap();
    let db = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&db).unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", &root, "now")
        .unwrap();
    LibraryService::new(&mut conn).select("music").unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    tagwise_review::save_config(
        &conn,
        &tagwise_llm::Config {
            enabled: true,
            endpoint,
            model,
            ..Default::default()
        },
    )
    .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES('ai-instructions','AI Instructions','1')",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO producer_arguments(producer_id,name,value_json) VALUES('ai-instructions','instruction',?1)",
        [serde_json::json!({"type":"string","value":"Use files mode. For every supplied file propose setting its title tag to Local Review Test. This requested title is authoritative. Do not propose any other changes."}).to_string()]).unwrap();
    drop(conn);
    let run = Command::new(env!("CARGO_BIN_EXE_tagwise"))
        .args(["run-producer", "ai-instructions", "music", "live"])
        .env("TAGWISE_DATA_DIR", data.path())
        .env("TAGWISE_CONFIG_DIR", data.path().join("config"))
        .env("TAGWISE_PLUGIN_DIR", data.path().join("plugins"))
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let conn = tagwise_database::open(&db).unwrap();
    let batch = operation_store::load(&conn, "live").unwrap().unwrap();
    assert_eq!(batch.operations.len(), 1, "{batch:?}");
    assert_eq!(batch.operations[0].review, ReviewStatus::Pending);
    assert_eq!(std::fs::read(&file).unwrap(), audio);
    eprintln!("Live producer generated one pending proposal without writing the fixture");
    drop(conn);

    run_terminal_steps_with_timeout(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"3"),
            ("ai-instructions", b"\x1bOR"),
            (
                "PgUp/PgDn Conversation",
                b"Accept the only pending title proposal using the review tool, then summarize.\r",
            ),
            ("changed proposals", b"\tq"),
        ],
        Duration::from_secs(195),
    );

    let conn = tagwise_database::open(&db).unwrap();
    let batch = operation_store::load(&conn, "live").unwrap().unwrap();
    assert_eq!(batch.operations[0].review, ReviewStatus::Accepted);
    let version = review_store::version(&conn, "live").unwrap();
    assert_eq!(version.revision, 1);
    assert!(version.turn.is_some());
    eprintln!("Live assistant accepted the proposal and persisted revision 1");
    assert_eq!(std::fs::read(&file).unwrap(), audio);
    drop(conn);

    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"3"),
            ("ai-instructions", b"\x1bOQ"),
            ("Original proposals", b"\x1b[H\r"),
            ("Pending", b"\r\x1bOR"),
            ("Accepted", b"\x1bOQ"),
            ("Original proposals", b"\x1b[Hc"),
            ("Pending", b"A\r"),
            ("Confirm apply", b"\r"),
            ("Scan complete", b"q"),
        ],
    );

    let conn = tagwise_database::open(&db).unwrap();
    let batch = operation_store::load(&conn, "live").unwrap().unwrap();
    assert_eq!(batch.status, BatchStatus::Applied);
    assert_eq!(review_store::version(&conn, "live").unwrap().revision, 2);
    assert_eq!(
        review_store::revisions(&conn, "live").unwrap()[2].parent,
        Some(0)
    );
    let files = indexed_files_for_tags(&conn, "music").unwrap();
    assert_eq!(files[0].metadata.tags["title"], ["Local Review Test"]);
    assert_ne!(std::fs::read(&file).unwrap(), audio);
}

fn ai_settings_fixture(data: &std::path::Path) -> rusqlite::Connection {
    let root = data.join("Music");
    std::fs::create_dir(&root).unwrap();
    let mut conn = tagwise_database::open(data.join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "now")
        .unwrap();
    conn
}

#[test]
fn edits_local_ai_settings_without_a_daemon() {
    let data = tempfile::tempdir().unwrap();
    drop(ai_settings_fixture(data.path()));
    let output = run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b","),
            ("AI", b"G\r"),
            ("Enable AI", b"\rjj\r\x1b[3~http://127.0.0.1:11435\rq"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("Ollama address"), "{screen}");
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let config = tagwise_review::load_config(&conn).unwrap();
    assert!(config.enabled);
    assert_eq!(config.endpoint, "http://127.0.0.1:11435");
    assert_eq!(
        config.generation_tokens,
        tagwise_llm::Config::default().generation_tokens
    );
}

#[test]
#[ignore = "requires a running local Ollama daemon and an installed model"]
fn selects_an_installed_ollama_model_in_settings() {
    let data = tempfile::tempdir().unwrap();
    let model = std::env::var("TAGWISE_OLLAMA_MODEL").expect("set TAGWISE_OLLAMA_MODEL");
    let endpoint = std::env::var("TAGWISE_OLLAMA_ENDPOINT")
        .unwrap_or_else(|_| tagwise_llm::Config::default().endpoint);
    use tagwise_llm::Provider;
    let provider = tagwise_llm::Ollama::new(&endpoint).unwrap();
    let mut models = provider
        .models(&tagwise_llm::Config::default().control(Default::default()))
        .unwrap();
    models.sort_by(|a, b| a.name.cmp(&b.name));
    models.dedup_by(|a, b| a.name == b.name);
    let cursor = models
        .iter()
        .position(|item| item.name == model)
        .expect("installed model");
    let mut keys = vec![b'j'; cursor];
    keys.push(b'\r');
    let conn = ai_settings_fixture(data.path());
    tagwise_review::save_config(
        &conn,
        &tagwise_llm::Config {
            endpoint,
            ..Default::default()
        },
    )
    .unwrap();
    drop(conn);
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b","),
            ("AI", b"G\r"),
            ("Enable AI", b"\rjjj\r"),
            (&model, &keys),
            ("Test connection", b"q"),
        ],
    );
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let config = tagwise_review::load_config(&conn).unwrap();
    assert!(config.enabled);
    assert_eq!(config.model, model);
}

#[test]
fn attaches_selected_tracks_and_opens_the_assistants_review() {
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };
    use tagwise_core::{OperationKind, ReviewStatus};
    use tagwise_database::{LibraryService, indexed_files, operation_store, synchronize};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    let track = root.join("Attached Track.mp3");
    std::fs::write(&track, audio).unwrap();
    std::fs::write(root.join("Unselected Track.mp3"), audio).unwrap();

    let db = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&db).unwrap();
    let mut libraries = LibraryService::new(&mut conn);
    libraries
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    libraries.select("music").unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    let file_id = indexed_files(&conn, "music")
        .unwrap()
        .into_iter()
        .find(|file| file.path == "Attached Track.mp3")
        .unwrap()
        .id;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    tagwise_review::save_config(
        &conn,
        &tagwise_llm::Config {
            enabled: true,
            provider: tagwise_llm::ProviderKind::OpenAi,
            endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
            model: "test-model".into(),
            ..Default::default()
        },
    )
    .unwrap();
    drop(conn);
    let server = std::thread::spawn(move || {
        let actions = [
            json!({"action":"tracks","attached_only":true}),
            json!({"action":"queue_tags","edits":[{"track":file_id,"field":"title","values":["Attached Track"]}]}),
            json!({"action":"reply","text":"Queued a title correction."}),
            json!({"action":"reply","text":"No track attachments."}),
        ];
        for (index, action) in actions.into_iter().enumerate() {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = BufReader::new(&mut socket);
            let mut length = None;
            loop {
                let mut line = String::new();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(value.trim().parse().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            request.read_exact(&mut body).unwrap();
            let messages: Value = serde_json::from_slice(&body).unwrap();
            let last = messages["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap();
            if index == 1 {
                assert!(last.contains(&file_id), "{last}");
                assert!(last.contains("Attached Track.mp3"), "{last}");
                assert!(!last.contains("Unselected Track.mp3"), "{last}");
            }
            if index == 3 {
                let context = &messages["messages"].as_array().unwrap();
                assert!(
                    context[context.len() - 2]["content"]
                        .as_str()
                        .unwrap()
                        .contains(r#""attached_track_count":0"#)
                );
            }
            let response = json!({"choices":[{"message":{"content":action.to_string()},"finish_reason":"stop"}]}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });
    run_from_overview(
        data.path(),
        &root,
        &[
            ("overview", b" \x1bOR"),
            ("1 attached", b"\t3"),
            ("Tag Summary · artist", b"\r"),
            ("Space Select track", b" \x1bOR"),
            (
                "Workspace assistant",
                b"Correct this track's title using its filename.\r",
            ),
            (
                "F7 Open assistant review",
                b"\x1b[19~\x1b[19~Are there any attached tracks?\r",
            ),
            ("No track attachments.", b"\x1b[18~"),
            ("Batch 1/1", b"q"),
        ],
    );
    server.join().unwrap();
    let conn = tagwise_database::open(&db).unwrap();
    let batches = operation_store::prepared_batches(&conn, "music").unwrap();
    assert_eq!(batches.len(), 1);
    let batch = operation_store::load(&conn, &batches[0]).unwrap().unwrap();
    let [proposal] = batch.operations.as_slice() else {
        panic!("Expected exactly one proposal");
    };
    assert_eq!(proposal.target, "Attached Track.mp3");
    assert_eq!(proposal.review, ReviewStatus::Pending);
    let OperationKind::UpdateTags { tags } = &proposal.kind else {
        panic!("Expected a tag update");
    };
    assert_eq!(tags["title"], ["Attached Track"]);
    assert_eq!(std::fs::read(track).unwrap(), audio);
}

#[test]
fn global_assistant_shortcut_works_in_editor_help_and_settings() {
    let data = tempfile::tempdir().unwrap();
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("Folder path", b"\x1b[19~"),
            ("Workspace assistant", b"draft\x1b[19~\x1b[Z?"),
            ("Keyboard shortcuts", b"\x1b[19~"),
            ("Workspace assistant", b"\x1b[3~/exit\r?q"),
        ],
    );
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"\x1b[Z,"),
            ("Show contextual details", b"\x1b[19~"),
            ("Workspace assistant", b"\x1b[19~q"),
        ],
    );
}
