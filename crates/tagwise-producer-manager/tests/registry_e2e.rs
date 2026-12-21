use std::{fs, path::Path};

use tagwise_producer_manager::{ProducerManager, ProducerConfig};
use tagwise_plugin_protocol::ArgumentValue;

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
        assert!(request.contains("Example Artist"));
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
    let source = root.join("local");
    project(&source);
    manager.install(&source).unwrap();
    assert!(manager.install(&source).is_err());
    let installed = manager.installed.join("local");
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
