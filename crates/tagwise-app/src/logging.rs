pub fn timed<T, E>(task: &str, run: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    let start = std::time::Instant::now();
    let result = run();
    tracing::info!(
        task,
        duration_ms = start.elapsed().as_secs_f64() * 1000.0,
        success = result.is_ok(),
        "task finished"
    );
    result
}
