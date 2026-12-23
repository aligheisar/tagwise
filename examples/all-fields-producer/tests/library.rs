#![cfg(target_os = "linux")]

use std::{fs, path::PathBuf, process::Command};
use tagwise_core::{ExecutionStatus, ReviewStatus};
use tagwise_metadata::{LoftyMetadata, read_common_tags};
use tagwise_producer_manager::{ProducerConfig, ProducerManager};

#[test]
#[ignore = "set TAGWISE_TEST_LIBRARY to a library to copy and exercise"]
fn exercise_library() {
    let source = PathBuf::from(std::env::var_os("TAGWISE_TEST_LIBRARY").unwrap());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("music");
    assert!(
        Command::new("cp")
            .args(["-R", "--"])
            .arg(source)
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    let mut conn = tagwise_database::open(temp.path().join("library.sqlite")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Test library", &root, "now")
        .unwrap();
    tagwise_database::synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let indexed = tagwise_database::indexed_files(&conn, "lib").unwrap().len();
    let manager = ProducerManager {
        installed: temp.path().join("config/tagwise/plugins"),
        built_in: vec![],
        builds: temp.path().join("builds"),
        cargo: "cargo".into(),
    };
    let project = manager.installed.join("all-fields-producer");
    fs::create_dir_all(project.join("src")).unwrap();
    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/tagwise-sdk")
        .canonicalize()
        .unwrap();
    fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"[package]
name = "all-fields-producer"
version = "0.1.0"
edition = "2024"

[dependencies]
tagwise-sdk = {{ path = {sdk:?} }}
"#
        ),
    )
    .unwrap();
    fs::write(project.join("src/main.rs"), include_str!("../src/main.rs")).unwrap();
    let registry = manager.refresh(&conn);
    let id = "example.all-fields";
    assert!(
        registry.producers.contains_key(id),
        "{:?}",
        registry
            .diagnostics
            .iter()
            .map(|diagnostic| &diagnostic.message)
            .collect::<Vec<_>>()
    );
    registry
        .configure(
            &mut conn,
            id,
            ProducerConfig {
                enabled: true,
                arguments: Default::default(),
            },
        )
        .unwrap();
    let mut batch = registry
        .run_for_review(&mut conn, &[id.into()], "lib", "batch")
        .unwrap()
        .batch;
    for operation in &mut batch.operations {
        operation.review = ReviewStatus::Accepted;
    }
    tagwise_operations::execute_batch(&mut conn, &mut batch, "now").unwrap();
    let applied = batch
        .operations
        .iter()
        .filter(|op| op.execution == ExecutionStatus::Applied)
        .count();
    println!(
        "{indexed} indexed, {} proposed, {applied} applied",
        batch.operations.len()
    );
    for operation in &batch.operations {
        if operation.execution == ExecutionStatus::Applied {
            let tagwise_core::OperationKind::UpdateTags { tags } = &operation.kind else {
                panic!("expected tag edit")
            };
            let actual = read_common_tags(&root.join(&operation.target)).unwrap();
            for (field, values) in tags {
                assert_eq!(
                    actual.get(field),
                    Some(values),
                    "{}: {field}",
                    operation.target
                );
            }
        }
    }
    for event in tagwise_database::operation_store::history(&conn, "batch").unwrap() {
        if event.event != "applied" {
            let target = batch
                .operations
                .iter()
                .find(|op| op.id == event.operation_id)
                .map(|op| op.target.as_str())
                .unwrap_or("?");
            println!("{target}: {}", event.details);
        }
    }
    assert_eq!(applied, batch.operations.len(), "see recorded errors above");
}
