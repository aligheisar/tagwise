use std::{fs, path::Path};

use tagwise_plugin_protocol::ArgumentValue;
use tagwise_producer_manager::{ProducerConfig, ProducerManager, ProducerStep};

fn project(path: &Path) {
    fs::create_dir_all(path.join("src")).unwrap();
    fs::write(
        path.join("Cargo.toml"),
        "[package]\nname = \"producer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        path.join("src/main.rs"),
        r##"use std::io::Read;
fn main() {
    let mut request = String::new();
    std::io::stdin().read_to_string(&mut request).unwrap();
    if request.contains("\"describe\"") {
        println!("{}", r#"{"protocol_version":1,"payload":{"type":"metadata","metadata":{
            "id":"test","name":"test","title":"Test","description":"Example","version":"1",
            "tags":[],"arguments":[{"name":"artist","description":"Artist","required":true,"kind":{"type":"string","choices":null},"value":null}]
        }}}"#);
    } else {
        let artist = ["Example Artist", "Second Artist"]
            .into_iter()
            .find(|artist| request.contains(artist))
            .expect("expected an artist argument");
        eprintln!("{artist}");
        println!("{}", r#"{"protocol_version":1,"payload":{"type":"output","output":{"proposals":[],"diagnostics":[]}}}"#);
    }
}"##,
    )
    .unwrap();
}

#[test]
fn cargo_discovery_cache_execution_and_removal() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let builtin = root.join("builtin");
    let mut manager = ProducerManager {
        installed: root.join("plugins"),
        built_in: vec![builtin.clone()],
        builds: root.join("builds"),
        cargo: "cargo".into(),
    };
    let installed = manager.installed.join("local");
    project(&installed);
    let bad = builtin.join("bad-manifest");
    fs::create_dir_all(&bad).unwrap();
    fs::write(bad.join("Cargo.toml"), "not a manifest").unwrap();
    let broken = builtin.join("broken");
    project(&broken);
    fs::write(
        broken.join("src/main.rs"),
        "compile_error!(\"test compiler error\");",
    )
    .unwrap();
    let incompatible = builtin.join("incompatible");
    project(&incompatible);
    let incompatible_src = incompatible.join("src/main.rs");
    fs::write(
        &incompatible_src,
        fs::read_to_string(&incompatible_src)
            .unwrap()
            .replace("protocol_version\":1", "protocol_version\":999"),
    )
    .unwrap();

    let database = root.join("test.sqlite");
    let mut conn = tagwise_database::open(&database).unwrap();
    let registry = manager.refresh(&conn);
    for expected in [
        "cargo metadata",
        "test compiler error",
        "unsupported plugin protocol version",
    ] {
        assert!(
            registry
                .diagnostics
                .iter()
                .any(|entry| entry.message.contains(expected)),
            "{expected}: {:?}",
            registry
                .diagnostics
                .iter()
                .map(|d| &d.message)
                .collect::<Vec<_>>()
        );
    }
    assert!(registry.producers.contains_key("test"));
    // Later refreshes exercise the valid producer's cache and configuration.
    fs::remove_dir_all(&builtin).unwrap();
    let cached = artifacts(&manager.builds);
    assert_eq!(cached.len(), 1);
    manager.refresh(&conn);
    assert_eq!(artifacts(&manager.builds), cached);

    let arguments = [(
        "artist".into(),
        ArgumentValue::String("Example Artist".into()),
    )]
    .into();
    registry
        .configure(
            &mut conn,
            "test",
            ProducerConfig {
                enabled: false,
                arguments,
            },
        )
        .unwrap();
    let music = root.join("music");
    fs::create_dir(&music).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Music", &music, "now")
        .unwrap();
    drop(conn);

    let mut conn = tagwise_database::open(&database).unwrap();
    let registry = manager.refresh(&conn);
    let config = registry.configuration(&conn, "test").unwrap();
    assert!(!config.enabled);
    assert_eq!(
        config.arguments["artist"],
        ArgumentValue::String("Example Artist".into())
    );
    assert!(registry.run(&mut conn, "test", "lib", "batch").is_err());
    registry.set_enabled(&conn, "test", true).unwrap();
    let run = registry.run(&mut conn, "test", "lib", "batch").unwrap();
    tagwise_database::operation_store::prepare(&mut conn, &run.batch, "now").unwrap();

    let steps =
        [("first", "Example Artist"), ("second", "Second Artist")].map(|(instance_id, artist)| {
            ProducerStep {
                instance_id: instance_id.into(),
                producer_id: "test".into(),
                arguments: [("artist".into(), ArgumentValue::String(artist.into()))].into(),
            }
        });
    let run = registry
        .run_steps_for_review(&mut conn, &steps, "lib", "step-batch")
        .unwrap();
    assert_eq!(run.summaries.len(), 2);
    assert!(run.summaries.iter().all(|summary| summary.total == 0));
    let artists: Vec<_> = run.stderr.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(artists, ["Test: Example Artist", "Test: Second Artist"]);

    let dependency = installed.join("dependency");
    fs::create_dir_all(dependency.join("src")).unwrap();
    fs::write(
        dependency.join("Cargo.toml"),
        "[package]\nname = \"dependency\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let dependency_source = dependency.join("src/lib.rs");
    fs::write(&dependency_source, "pub const VALUE: u8 = 1;").unwrap();
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(installed.join("Cargo.toml"))
            .unwrap(),
        "[dependencies]\ndependency = {{ path = \"dependency\" }}"
    )
    .unwrap();
    assert!(manager.refresh(&conn).producers.contains_key("test"));
    assert_eq!(artifacts(&manager.builds).len(), 2);
    fs::write(dependency_source, "pub const VALUE: u8 = 2;").unwrap();
    assert!(manager.refresh(&conn).producers.contains_key("test"));
    assert_eq!(artifacts(&manager.builds).len(), 3);
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(installed.join("src/main.rs"))
            .unwrap(),
        "// edited"
    )
    .unwrap();
    assert!(manager.refresh(&conn).producers.contains_key("test"));
    assert_eq!(artifacts(&manager.builds).len(), 4);

    manager.cargo = root.join("missing-cargo").into_os_string();
    assert!(
        manager
            .refresh(&conn)
            .diagnostics
            .iter()
            .any(|entry| entry.message.contains("could not start cargo metadata"))
    );
    fs::remove_dir_all(&installed).unwrap();
    assert!(!manager.refresh(&conn).producers.contains_key("test"));
    assert!(
        tagwise_database::operation_store::load(&conn, "batch")
            .unwrap()
            .is_some()
    );
    assert!(
        conn.query_row(
            "SELECT enabled FROM producers WHERE id = 'test'",
            [],
            |row| row.get::<_, bool>(0)
        )
        .unwrap()
    );
}

fn artifacts(dir: &Path) -> Vec<(std::path::PathBuf, std::time::SystemTime)> {
    let mut artifacts: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| (entry.path(), entry.metadata().unwrap().modified().unwrap()))
        .collect();
    artifacts.sort();
    artifacts
}

#[cfg(target_os = "linux")]
#[test]
fn ordered_review_allows_vacated_destinations_and_filters_repeated_tags() {
    use serde_json::json;
    use tagwise_core::{BatchStatus, ExecutionStatus, ReviewStatus};
    use tagwise_database::{indexed_files, operation_store, synchronize};
    use tagwise_metadata::{LoftyMetadata, read_common_tags};

    let temp = tempfile::tempdir().unwrap();
    let manager = ProducerManager {
        installed: temp.path().join("plugins"),
        built_in: vec![],
        builds: temp.path().join("builds"),
        cargo: "cargo".into(),
    };
    let music = temp.path().join("music");
    fs::create_dir(&music).unwrap();
    let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
    for name in ["a.mp3", "c.mp3"] {
        fs::write(music.join(name), audio).unwrap();
    }
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Music", &music, "now")
        .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let files = indexed_files(&conn, "lib").unwrap();
    let rename = |id: &str, destination: &str| {
        json!({
            "target": {"type": "file", "id": id},
            "kind": {"type": "rename_file", "destination": destination},
        })
    };
    let tag = json!({
        "target": {"type": "file", "id": files[1].id},
        "kind": {"type": "update_tags", "tags": {"title": ["Ordered title"]}},
    });
    for (id, proposals) in [
        (
            "stage-one",
            vec![rename(&files[0].id, "b.mp3"), tag.clone()],
        ),
        ("stage-two", vec![tag, rename(&files[1].id, "a.mp3")]),
    ] {
        let project_path = manager.installed.join(id);
        project(&project_path);
        let description = json!({"protocol_version": 1, "payload": {"type": "metadata", "metadata": {
            "id": id, "name": id, "title": id, "description": "", "version": "1", "tags": [], "arguments": [],
        }}});
        let output = json!({"protocol_version": 1, "payload": {"type": "output", "output": {
            "proposals": proposals, "diagnostics": [],
        }}});
        fs::write(project_path.join("src/main.rs"), format!(r#"
            use std::io::Read;
            fn main() {{
                let mut request = String::new();
                std::io::stdin().read_to_string(&mut request).unwrap();
                println!("{{}}", if request.contains("\"describe\"") {{ {description:?} }} else {{ {output:?} }});
            }}
        "#, description = description.to_string(), output = output.to_string())).unwrap();
    }
    let registry = manager.refresh(&conn);
    let ordered = ["stage-one", "stage-two"].map(str::to_owned);
    let run = registry
        .run_ordered(&mut conn, &ordered, "lib", "rejected")
        .unwrap();
    let [first, second] = run.summaries.as_slice() else {
        panic!("expected a summary for each stage");
    };
    assert_eq!(first.total, 2);
    assert_eq!(first.changes["Update title tag"], 1);
    assert_eq!(first.changes["Rename file"], 1);
    assert_eq!(second.total, 1);
    assert_eq!(second.changes.len(), 1);
    assert_eq!(second.changes["Rename file"], 1);
    let mut rejected = run.batch;
    assert_eq!(rejected.operations.len(), 3);
    tagwise_operations::validate_batch_review(
        &conn,
        &rejected.operations[2],
        &rejected.operations[..2],
    )
    .unwrap();
    rejected.operations[0].review = ReviewStatus::Rejected;
    rejected.operations[2].review = ReviewStatus::Accepted;
    tagwise_operations::execute_batch(&mut conn, &mut rejected, "now").unwrap();
    assert_eq!(rejected.operations[2].execution, ExecutionStatus::Conflict);
    assert_eq!(fs::read(music.join("a.mp3")).unwrap(), audio);
    assert_eq!(fs::read(music.join("c.mp3")).unwrap(), audio);
    assert!(!music.join("b.mp3").exists());

    let mut accepted = registry
        .run_ordered(&mut conn, &ordered, "lib", "accepted")
        .unwrap()
        .batch;
    operation_store::prepare(&mut conn, &accepted, "now").unwrap();
    let legacy = operation_store::latest_producer_runs(&conn, "lib").unwrap();
    assert_eq!(&legacy["stage-one"], first);
    assert_eq!(&legacy["stage-two"], second);
    for index in 0..accepted.operations.len() {
        let op = &accepted.operations[index];
        tagwise_operations::validate_batch_review(&conn, op, &accepted.operations[..index])
            .unwrap();
        accepted.operations[index] = operation_store::save_review(
            &conn,
            &accepted.id,
            op,
            op.kind.clone(),
            ReviewStatus::Accepted,
        )
        .unwrap();
    }
    tagwise_operations::execute_prepared_batch(&mut conn, &mut accepted, "now").unwrap();
    assert_eq!(
        accepted.status,
        BatchStatus::Applied,
        "{:#?}",
        accepted.operations
    );
    assert!(!music.join("c.mp3").exists());
    assert_eq!(
        read_common_tags(&music.join("a.mp3")).unwrap()["title"],
        ["Ordered title"]
    );
    assert_eq!(fs::read(music.join("b.mp3")).unwrap(), audio);
}

#[test]
fn scaffolded_project_is_discovered_and_can_be_removed() {
    let temp = tempfile::tempdir().unwrap();
    let cargo_config = temp.path().join(".cargo");
    fs::create_dir(&cargo_config).unwrap();
    fs::write(
        cargo_config.join("config.toml"),
        "[profile.dev]\ndebug = 0\nincremental = false\n",
    )
    .unwrap();
    let manager = ProducerManager {
        installed: temp.path().join("plugins"),
        built_in: Vec::new(),
        builds: temp.path().join("builds"),
        cargo: "cargo".into(),
    };
    let conn = tagwise_database::open(temp.path().join("test.sqlite")).unwrap();
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tagwise-sdk");
    let mut metadata = tagwise_plugin_protocol::ProducerMetadata {
        id: "custom.example".into(),
        name: "example".into(),
        title: "My \"custom\" producer".into(),
        description: "A starter producer".into(),
        version: "0.1.0".into(),
        impact: Some(tagwise_plugin_protocol::ProducerImpact {
            uses: vec!["artist tag".into()],
            changes: vec![tagwise_plugin_protocol::ProducerChange::new(
                "Update artist tag",
            )],
        }),
        tags: vec!["custom".into()],
        arguments: Vec::new(),
    };

    let name = std::mem::replace(&mut metadata.name, "../escape".into());
    assert!(manager.create_project(&metadata, Some(&sdk)).is_err());
    metadata.name = name;
    manager.create_project(&metadata, Some(&sdk)).unwrap();
    assert!(manager.create_project(&metadata, Some(&sdk)).is_err());

    let registry = manager.refresh(&conn);
    assert!(
        registry.diagnostics.is_empty(),
        "{:?}",
        registry
            .diagnostics
            .iter()
            .map(|d| &d.message)
            .collect::<Vec<_>>()
    );
    let producer = &registry.producers[&metadata.id];
    assert_eq!(
        serde_json::to_value(producer.metadata()).unwrap(),
        serde_json::to_value(&metadata).unwrap()
    );
    assert!(registry.removable(&metadata.id));
    registry.uninstall(&metadata.id).unwrap();
    assert!(!manager.refresh(&conn).producers.contains_key(&metadata.id));
}
