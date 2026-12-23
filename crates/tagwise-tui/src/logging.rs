use std::{fs, io, path::PathBuf};
use tracing_subscriber::EnvFilter;

pub fn init(tui: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "tagwise=info".into());
    let subscriber = tracing_subscriber::fmt().with_env_filter(filter);
    if tui && let Ok(file) = open_log() {
        subscriber
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init();
    } else {
        subscriber.with_writer(io::stderr).init();
    }
}

pub fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".cache"))
        })
        .map(|root| root.join("tagwise"))
}

fn open_log() -> io::Result<fs::File> {
    let directory = cache_dir()
        .ok_or_else(|| io::Error::other("cache directory unavailable"))?
        .join("logs");
    fs::create_dir_all(&directory)?;
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(directory.join("tagwise.log"))
}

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
