use std::{
    fs, thread,
    time::{Duration, Instant},
};

use tagwise_app::{
    App, InitialReview, ReviewDecision, Scan, ScanMode, TagChange,
    domain::{BatchStatus, ReviewStatus},
};

#[test]
fn a_frontend_can_scan_review_apply_and_refresh_through_the_app() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("track.mp3"),
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();

    let mut app = App::open_at(workspace.path(), workspace.path()).unwrap();
    app.save_presentation_preferences(
        "tui_preferences",
        &serde_json::json!({"show_inspector": false, "initial_review": "rejected"}),
    )
    .unwrap();
    assert_eq!(app.initial_review().unwrap(), InitialReview::Rejected);
    app.save_initial_review(InitialReview::Pending).unwrap();
    let preferences: serde_json::Value = app
        .load_presentation_preferences("tui_preferences")
        .unwrap()
        .unwrap();
    assert_eq!(preferences["show_inspector"], false);

    let library = app.open_folder(&root).unwrap();
    assert_eq!(app.selected_library().unwrap().unwrap().id, library.id);
    let mut scan = app.scan(library.id.clone(), ScanMode::Open);
    finish_scan(&mut scan);
    let (file, _) = scan.take_index().unwrap().files.remove(0);
    let initial_review = app.initial_review().unwrap();
    let staged = app
        .stage_tag_changes(
            &library.id,
            None,
            vec![TagChange {
                file_id: file.id,
                path: file.path,
                expected: file.state,
                field: "artist".into(),
                values: Some(vec!["Example".into()]),
                depends_on_pending: false,
                destination: None,
            }],
            initial_review,
        )
        .unwrap();
    let mut review = app.review_batch(&library.id, &staged.batch.id).unwrap();
    assert_eq!(review.batch.operations[0].review, ReviewStatus::Pending);

    let accepted = app
        .review_operations(
            &mut review.batch,
            review.version,
            &[0],
            ReviewDecision::Accept,
        )
        .unwrap();
    assert!(
        app.review_operations(
            &mut review.batch,
            review.version,
            &[0],
            ReviewDecision::Reject
        )
        .is_err()
    );
    assert_eq!(review.batch.operations[0].review, ReviewStatus::Accepted);
    let outcome = app
        .start_apply(review.batch, Some(accepted), |_| {})
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(outcome.status, BatchStatus::Applied);

    let mut refresh = app.refresh_after_apply(&outcome).unwrap();
    finish_scan(&mut refresh);
    let index = refresh.take_index().unwrap();
    assert_eq!(index.files[0].0.metadata.tags["artist"], ["Example"]);
    assert_eq!(app.history(&library.id).batches.len(), 1);
}

fn finish_scan(scan: &mut Scan) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while scan.running() {
        assert!(Instant::now() < deadline, "scan did not finish");
        scan.update();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(scan.succeeded(), "{:?}", scan.error());
}

#[test]
fn producer_history_survives_reopening_with_zero_proposals() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("music");
    let other_root = workspace.path().join("other");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&other_root).unwrap();
    let mut app = App::open_at(workspace.path(), workspace.path()).unwrap();
    let library = app.open_folder(&root).unwrap().id;
    let other_library = app.open_folder(&other_root).unwrap().id;
    let (catalog, _) = app
        .start_ordered_producer_discovery()
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    let step = app.new_producer_step(&catalog, "renamer".into()).unwrap();
    app.start_batch_generation(
        library.clone(),
        std::sync::Arc::new(catalog),
        vec![step.clone()],
        InitialReview::Pending,
        tagwise_app::Cancel::default(),
        |_| {},
    )
    .unwrap()
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(
        app.latest_producer_runs(&library).unwrap().by_step[&step.instance_id].total,
        0
    );
    drop(app);

    let app = App::open_at(workspace.path(), workspace.path()).unwrap();
    for (id, expected) in [(library, Some(0)), (other_library, None)] {
        let saved = app
            .start_saved_producer_runs(id)
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(saved.get("renamer").map(|run| run.total), expected);
    }
}
