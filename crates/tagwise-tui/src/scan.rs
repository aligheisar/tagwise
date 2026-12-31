use ratatui::text::Text;
use tagwise_app::{Scan, ScanMode};

pub fn progress_ratio(scan: &Scan) -> Option<f64> {
    if !scan.running() || scan.cancellation_requested() {
        return None;
    }
    let state = scan.progress();
    let total = state.discovered?;
    if total == 0 || state.summary.is_some() {
        return None;
    }
    Some(state.processed.min(total) as f64 / total as f64)
}

pub fn view(scan: &Scan, theme: &crate::theme::Theme) -> Text<'static> {
    use crate::components::{Status, progress};
    if scan.cancelled() {
        return progress("Scan cancelled", Status::Muted, [], theme);
    }
    if let Some(error) = scan.error() {
        return progress(
            "Scan failed",
            Status::Error,
            [error.escape_debug().to_string()],
            theme,
        );
    }
    if scan.running() && scan.cancellation_requested() {
        return progress("Cancelling scan…", Status::Working, [], theme);
    }
    let state = scan.progress();
    if !scan.running()
        && let Some((indexed, unchanged, missing, failed)) = state.summary
    {
        return progress(
            "Scan complete",
            if failed == 0 {
                Status::Success
            } else {
                Status::Warning
            },
            [format!(
                "{indexed} indexed · {unchanged} unchanged · {missing} missing · {failed} failed"
            )],
            theme,
        );
    }
    if scan.succeeded() && scan.mode() == ScanMode::AfterApply {
        return progress(
            "Scan complete",
            Status::Success,
            ["Library index is current".into()],
            theme,
        );
    }
    let Some(count) = state.discovered else {
        let title = match scan.mode() {
            ScanMode::Load => "Loading indexed files…",
            ScanMode::Open | ScanMode::AfterApply => "Checking library index…",
            ScanMode::Scan | ScanMode::Refresh => "Discovering audio files…",
        };
        return progress(title, Status::Working, [], theme);
    };
    if state.summary.is_some() {
        return progress("Loading indexed files…", Status::Working, [], theme);
    }
    let activity = state.reading.as_ref().map_or_else(
        || {
            if state.processed == count && count > 0 {
                "Finalizing the library index…".into()
            } else {
                "Checking the library index…".into()
            }
        },
        |path| format!("Reading {}", path.to_string_lossy().escape_debug()),
    );
    progress(
        format!("{count} audio files found"),
        Status::Working,
        [activity],
        theme,
    )
}
