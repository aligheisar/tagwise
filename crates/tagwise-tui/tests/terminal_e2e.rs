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

fn run_from_overview(
    data: &std::path::Path,
    folder: &std::path::Path,
    steps: &[(&str, &[u8])],
) -> Vec<u8> {
    let mut startup: Vec<(&str, &[u8])> = vec![("complete", b"\r")];
    startup.extend(steps.iter().map(|(marker, key)| {
        (
            if *marker == "\x1b[?25l" {
                "Browse"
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
    let deadline = Instant::now() + Duration::from_secs(10);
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
                    "application exited before drawing: {status}; {:?}",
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
    let keys = format!("i{}\r", project.display());
    let output = run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"p"),
            ("x Run enabled", keys.as_bytes()),
            ("Cargo.toml:1", b"q"),
        ],
    );
    assert!(data.path().join("plugins/bad-plugin/Cargo.toml").is_file());
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("Cargo.toml:1"), "{screen:?}");
}

#[test]
fn adds_switches_and_remembers_libraries() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let albums = data.join("Albums");
    let records = data.join("Records");
    std::fs::create_dir(&albums).unwrap();
    std::fs::create_dir(&records).unwrap();

    let keys = format!("a{}/albu\r", data.display());
    let output = run_terminal_steps(
        data,
        None,
        &[("\x1b[?25l", keys.as_bytes()), ("complete", b"q")],
    );
    assert!(String::from_utf8_lossy(&output).contains("Welcome"));
    assert_eq!(selected_name(data), "Albums");

    let output = run_terminal_steps(data, Some(&records), &[("complete", b"q")]);
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("Navigate"), "{screen}");
    assert!(screen.contains("Scan progress"), "{screen}");
    assert_eq!(selected_name(data), "Records");
    let output = run_terminal_steps(data, None, &[("\x1b[?25l", b"k\r"), ("complete", b"q")]);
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
            ("complete", b"\r"),
            ("Browse", b"h"),
            ("▸", b"l"),
            ("second.mp3", b"jjkbq"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    for expected in [
        "1 indexed",
        "first.mp3",
        "second.mp3",
        "[missing]",
        "Inspector",
    ] {
        assert!(screen.contains(expected), "missing {expected}: {screen}");
    }
    assert!(
        screen.rfind("selection").unwrap() > screen.find("1 indexed").unwrap(),
        "{screen}"
    );
    assert_eq!(selected_name(data.path()), "Music");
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
    let output = run_terminal_steps(
        data.path(),
        Some(&root),
        &[("complete", b"\r"), ("scanned.mp3", b"q")],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("indexed"), "{screen}");
    let mut conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let library = tagwise_database::LibraryService::new(&mut conn)
        .selected()
        .unwrap()
        .unwrap();
    let files = tagwise_database::indexed_files(&conn, &library.id).unwrap();
    assert_eq!(files.len(), 1);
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
    assert!(!screen.contains("Scan progress"), "{screen}");
}

#[test]
fn selects_and_reorders_producers_across_launches() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    for (id, title) in [("alpha", "Alpha Producer"), ("beta", "Beta Producer")] {
        producer_project(data.path(), id, title, serde_json::json!([]));
    }
    run_from_overview(
        data.path(),
        &root,
        &[("\x1b[?25l", b"\rp"), ("Beta", b" Jbq")],
    );
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let order: String = conn.query_row(
        "SELECT group_concat(producer_id) FROM (SELECT producer_id FROM producer_order ORDER BY position)",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(order, "beta,alpha");
    let enabled: bool = conn
        .query_row(
            "SELECT enabled FROM producers WHERE id='alpha'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!enabled);
    drop(conn);

    let output = run_from_overview(
        data.path(),
        &root,
        &[("\x1b[?25l", b"\rp"), ("Disabled", b"q")],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(
        screen.find("Beta").unwrap() < screen.find("Alpha").unwrap(),
        "{screen}"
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
            "version": "1", "tags": [], "arguments": arguments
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
fn persists_confirmed_producer_arguments_without_a_save_key() {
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
            ("\x1b[?25l", b"p"),
            ("Typed", b"a j\r9\r"),
            ("constraints", b"\x7f3\rj j\rMix\r"),
            ("prefix: Mix", b"\r"),
            ("Editing prefix", b"extra"),
            ("a▏", b"\x1b"),
            ("prefix: Mix", b"\x1b"),
            ("Status", b"q"),
        ],
    );
    let conn = tagwise_database::open(data.path().join("tagwise.sqlite3")).unwrap();
    let mut statement = conn.prepare(
        "SELECT name, value_json FROM producer_arguments WHERE producer_id='typed' ORDER BY name"
    ).unwrap();
    let values = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let decoded: Vec<_> = values
        .into_iter()
        .map(|(name, value)| {
            (
                name,
                serde_json::from_str::<tagwise_core::ArgumentValue>(&value).unwrap(),
            )
        })
        .collect();
    use tagwise_core::ArgumentValue::{Boolean, Integer, String as TextValue};
    assert_eq!(
        decoded,
        [
            ("limit".into(), Integer(3)),
            ("mode".into(), TextValue("long".into())),
            ("normalize".into(), Boolean(true)),
            ("prefix".into(), TextValue("Mix".into())),
        ]
    );
    drop(statement);
    drop(conn);
    run_terminal_steps(
        data.path(),
        None,
        &[
            ("\x1b[?25l", b"p"),
            ("Typed", b"a"),
            ("Mix", b"\x1b"),
            ("Status", b"q"),
        ],
    );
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
    if request.contains("\"describe\"") {{ describe(); }} else {{ println!("{{}}", {:?}); }}
}}
"#,
        response.to_string()
    );
    std::fs::write(source, describe + &runner).unwrap();

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"\rp"),
            ("Reviewer", b"x"),
            ("Pending", b"h"),
            ("▸", b"l"),
            ("Pending", b"jj"),
            ("proposed.mp3", b"e"),
            ("Destination", b"\r\x1b[3~second.mp3\rs"),
            ("exists", b"\r\x1b[3~edited.mp3\rs jjr"),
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
            destination: "edited.mp3".into()
        }
    );
    assert_eq!(batch.operations[0].review, ReviewStatus::Accepted);
    assert_eq!(batch.operations[1].review, ReviewStatus::Rejected);
    assert_eq!(std::fs::read(root.join("first.mp3")).unwrap(), audio);
    assert_eq!(std::fs::read(root.join("second.mp3")).unwrap(), audio);
    assert!(!root.join("edited.mp3").exists());
    drop(conn);

    let output = run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"\rvv"),
            ("Rejected", b"jj"),
            ("edited.mp3", b"q"),
        ],
    );
    let screen = String::from_utf8_lossy(&output);
    assert!(screen.contains("edited.mp3"), "{screen}");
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
    for name in ["apply.mp3", "conflict.mp3", "pending.mp3", "rejected.mp3"] {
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
        ])
        .map(|(file, (destination, review))| {
            let mut op = tagwise_operations::propose_indexed_file(
                &conn,
                "music",
                &file.id,
                &file.path,
                "test",
                OperationKind::RenameFile {
                    destination: destination.into(),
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
            ("\x1b[?25l", b"\rvp"),
            ("Confirm apply", b"\x1b"),
            ("Batch", b"v"),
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
            ("\x1b[?25l", b"\rvp"),
            ("Confirm apply", b"\r"),
            ("issues", b"\r"),
            ("applied.mp3", b"H\rj"),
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
        ]
    );
    assert_eq!(
        operation_store::history(&conn, "test-apply").unwrap().len(),
        2
    );
    assert!(!root.join("apply.mp3").exists());
    assert_eq!(std::fs::read(root.join("applied.mp3")).unwrap(), audio);
    assert_eq!(std::fs::read(root.join("occupied.mp3")).unwrap(), audio);
    for name in ["conflict.mp3", "pending.mp3", "rejected.mp3"] {
        assert_eq!(std::fs::read(root.join(name)).unwrap(), audio);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn browses_history_and_rolls_back_one_operation_then_the_batch() {
    use tagwise_core::{BatchStatus, ExecutionStatus, OperationBatch, OperationKind, ReviewStatus};
    use tagwise_database::{LibraryService, indexed_files, operation_store, synchronize};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    for name in ["first.mp3", "second.mp3"] {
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
    let operations = indexed_files(&conn, "music")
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
            ("\x1b[?25l", b"\rH\ru"),
            ("rollback", b"\r"),
            ("new-first.mp3", b"q"),
        ],
    );
    assert_eq!(std::fs::read(root.join("first.mp3")).unwrap(), audio);
    assert!(root.join("new-second.mp3").exists());

    run_from_overview(
        data.path(),
        &root,
        &[
            ("\x1b[?25l", b"\rHj\rU"),
            ("rollback", b"\r"),
            ("new-second.mp3", b"q"),
        ],
    );
    assert_eq!(std::fs::read(root.join("second.mp3")).unwrap(), audio);
    assert!(!root.join("new-first.mp3").exists());
    assert!(!root.join("new-second.mp3").exists());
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
    for (rollback_id, original_id) in sources {
        assert_eq!(original_id, "history-original");
        let originals = operation_store::rollback_originals(&conn, &rollback_id).unwrap();
        assert_eq!(originals.len(), 1);
    }
    assert_eq!(
        operation_store::recorded_batches(&conn, "music")
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn saves_preferences_and_uses_them_after_restart() {
    use std::fs::{File, FileTimes};
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("Music");
    std::fs::create_dir(&root).unwrap();
    let audio = root.join("track.mp3");
    let mut bytes = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3").to_vec();
    std::fs::write(&audio, &bytes).unwrap();
    let database = data.path().join("tagwise.sqlite3");
    let mut conn = tagwise_database::open(&database).unwrap();
    LibraryService::new(&mut conn)
        .register("music", "Music", &root, "2026-01-01")
        .unwrap();
    synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {}).unwrap();
    let before = indexed_files(&conn, "music").unwrap().remove(0).state;
    drop(conn);

    run_from_overview(
        data.path(),
        &root,
        &[("\x1b[?25l", b", j "), ("saved", b"q")],
    );
    let mtime = std::fs::metadata(&audio).unwrap().modified().unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&audio, &bytes).unwrap();
    File::options()
        .write(true)
        .open(&audio)
        .unwrap()
        .set_times(FileTimes::new().set_modified(mtime))
        .unwrap();

    let output = run_terminal_steps(data.path(), Some(&root), &[("complete", b"q")]);
    let screen = String::from_utf8_lossy(&output);
    assert!(!screen.contains("Inspector"), "{screen}");
    let conn = tagwise_database::open(database).unwrap();
    let after = indexed_files(&conn, "music").unwrap().remove(0).state;
    assert_eq!(before.size, after.size);
    assert_eq!(before.modified_unix_nanos, after.modified_unix_nanos);
    assert_ne!(before.content_hash, after.content_hash);
}
