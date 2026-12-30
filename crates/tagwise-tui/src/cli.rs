use anyhow::Result;
use tagwise_app::{App, PluginDiagnostic};

pub fn prepare(app: &mut App, id: &str, library: &str, batch: &str) -> Result<()> {
    let run = app.prepare_producer(id, library, batch, print_diagnostic)?;
    if !run.stderr.is_empty() {
        eprintln!("{}", run.stderr);
    }
    for diagnostic in run.diagnostics {
        eprintln!("{diagnostic:?}");
    }
    println!(
        "Prepared batch {batch} with {} proposed operations",
        run.batch.operations.len()
    );
    Ok(())
}

pub fn preview(app: &mut App, library: &str, ids: &[String]) -> Result<()> {
    let projection = app.preview_producers(library, ids, print_diagnostic)?;
    println!("{}", serde_json::to_string_pretty(&projection)?);
    Ok(())
}

fn print_diagnostic(diagnostic: &PluginDiagnostic) {
    eprintln!("{}: {}", diagnostic.path.display(), diagnostic.message);
}
