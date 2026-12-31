use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::{App, RegisteredLibrary, ScanRepair, domain::IndexedFile};

pub struct TriageState {
    groups: Vec<TriageGroup>,
    confirming: bool,
    batch_confirming: bool,
    batch_details: Vec<String>,
    message: Option<String>,
    progress: Option<(Arc<AtomicUsize>, usize)>,
    group: usize,
    file: Option<usize>,
}

pub struct TriageGroup {
    pub label: String,
    pub files: Vec<TriageFailure>,
}

pub struct BatchReport {
    repaired: HashSet<String>,
    details: Vec<String>,
}

pub type BatchWorker = std::thread::JoinHandle<anyhow::Result<BatchReport>>;

pub struct TriageFailure {
    pub path: String,
    pub issue: &'static str,
    pub error: String,
}

impl TriageFailure {
    pub fn repair(&self) -> Option<ScanRepair> {
        ScanRepair::for_failure(&self.path, &self.error)
    }
}

fn frame(error: &str) -> Option<&str> {
    error
        .split_once("failed to parse frame '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .map(|(name, _)| name)
}

fn issue(error: &str) -> &'static str {
    match frame(error) {
        Some("TIPL") => "Unreadable credits",
        Some("TYER" | "TDRC" | "TDEN" | "TDRL") => "Invalid date tags",
        Some("UFID") => "Invalid file identifier",
        Some(_) => "Unreadable metadata frame",
        None if error.contains("no format could be determined") => "Unrecognized audio format",
        None if error.contains("failed to parse Aac file") => "Invalid AAC header",
        None => "Other scan failures",
    }
}

impl TriageState {
    pub fn new(files: &[(IndexedFile, usize)]) -> Self {
        let mut groups = BTreeMap::<String, Vec<TriageFailure>>::new();
        for (file, _) in files.iter().filter(|(file, _)| !file.missing) {
            let Some(error) = &file.scan_error else {
                continue;
            };
            let issue = issue(error);
            groups.entry(issue.into()).or_default().push(TriageFailure {
                path: file.path.clone(),
                issue,
                error: error.clone(),
            });
        }
        let mut groups: Vec<_> = groups
            .into_iter()
            .map(|(label, mut files)| {
                files.sort_by(|a, b| a.path.cmp(&b.path));
                TriageGroup { label, files }
            })
            .collect();
        groups.sort_by_key(|group| std::cmp::Reverse(group.files.len()));
        Self {
            groups,
            confirming: false,
            batch_confirming: false,
            batch_details: Vec::new(),
            message: None,
            progress: None,
            group: 0,
            file: None,
        }
    }

    pub fn selected(&self) -> Option<&TriageFailure> {
        self.groups.get(self.group)?.files.get(self.file?)
    }

    pub fn selected_repair(&self) -> Option<ScanRepair> {
        let file = self.selected()?;
        file.repair()
    }

    pub fn batch_count(&self) -> usize {
        self.groups.get(self.group).map_or(0, |group| {
            group
                .files
                .iter()
                .filter(|file| file.repair().is_some())
                .count()
        })
    }

    pub fn start_batch(
        &mut self,
        app: &App,
        library: &RegisteredLibrary,
    ) -> Option<std::io::Result<BatchWorker>> {
        if !std::mem::take(&mut self.batch_confirming) {
            return None;
        }
        let targets: Vec<_> = self.groups[self.group]
            .files
            .iter()
            .filter_map(|file| {
                let repair = file.repair()?;
                Some((file.path.clone(), file.error.clone(), repair))
            })
            .collect();
        self.message = Some(format!("Repairing {} files…", targets.len()));
        let completed = Arc::new(AtomicUsize::new(0));
        self.progress = Some((Arc::clone(&completed), targets.len()));
        let library = library.clone();
        Some(app.start_background("tagwise-triage-batch", move |app| {
            let mut report = BatchReport {
                repaired: Default::default(),
                details: Vec::with_capacity(targets.len()),
            };
            for (path, error, repair) in targets {
                let detail = match app.repair_scan_failure(&library, &path, &error, repair) {
                    Ok(backup) => {
                        report.repaired.insert(path.clone());
                        format!("{path}: repaired. Original backup: {}", backup.display())
                    }
                    Err(error) => format!("{path}: repair failed: {error:#}"),
                };
                report.details.push(detail);
                completed.fetch_add(1, Ordering::Relaxed);
            }
            Ok(report)
        }))
    }

    pub fn report_batch(&mut self, result: anyhow::Result<BatchReport>) -> bool {
        match result {
            Ok(report) => {
                self.message = Some(format!(
                    "Batch repair: {} repaired · {} failed · See details for results",
                    report.repaired.len(),
                    report.details.len() - report.repaired.len(),
                ));
                self.batch_details = report.details;
                self.remove_repaired(|path| report.repaired.contains(path));
                !report.repaired.is_empty()
            }
            Err(error) => {
                self.progress = None;
                self.message = Some(format!("Batch repair failed: {error:#}"));
                false
            }
        }
    }

    fn repair_target(&mut self) -> Option<(&str, &str, ScanRepair)> {
        if !std::mem::take(&mut self.confirming) {
            return None;
        }
        let file = self.selected()?;
        Some((&file.path, &file.error, self.selected_repair()?))
    }

    fn remove_repaired(&mut self, repaired: impl Fn(&str) -> bool) {
        let Some(group) = self.groups.get_mut(self.group) else {
            return;
        };
        group.files.retain(|file| !repaired(&file.path));
        if group.files.is_empty() {
            self.groups.remove(self.group);
            self.group = self.group.min(self.groups.len().saturating_sub(1));
            self.file = None;
        } else if let Some(file) = &mut self.file {
            *file = (*file).min(group.files.len() - 1);
        }
    }

    fn report_repair(&mut self, result: anyhow::Result<std::path::PathBuf>) -> bool {
        let (message, success) = match result {
            Ok(backup) => (
                format!("Repaired. Original backup: {}", backup.display()),
                true,
            ),
            Err(error) => (format!("Repair failed: {error:#}"), false),
        };
        if success && let Some(file) = self.selected() {
            let path = file.path.clone();
            self.remove_repaired(|candidate| candidate == path);
        }
        self.message = Some(message);
        success
    }

    pub fn refresh(&self, files: &[(IndexedFile, usize)]) -> Self {
        let mut updated = Self::new(files);
        updated.message.clone_from(&self.message);
        updated.progress.clone_from(&self.progress);
        updated.batch_details.clone_from(&self.batch_details);
        if let Some(old_group) = self.groups.get(self.group)
            && let Some(index) = updated
                .groups
                .iter()
                .position(|group| group.label == old_group.label)
        {
            updated.group = index;
            updated.file = self
                .file
                .map(|file| file.min(updated.groups[index].files.len() - 1));
        }
        updated
    }

    pub fn back(&mut self) -> bool {
        if std::mem::take(&mut self.batch_confirming) || std::mem::take(&mut self.confirming) {
            return true;
        }
        self.file.take().is_some()
    }

    pub fn confirm_repair(&mut self, app: &App, library: &RegisteredLibrary) -> Option<bool> {
        let (path, error, repair) = self.repair_target()?;
        let result = app.repair_scan_failure(library, path, error, repair);
        Some(self.report_repair(result))
    }

    pub fn groups(&self) -> &[TriageGroup] {
        &self.groups
    }

    pub fn group_index(&self) -> usize {
        self.group
    }

    pub fn file_index(&self) -> Option<usize> {
        self.file
    }

    pub fn select_group(&mut self, index: usize) {
        if index < self.groups.len() {
            self.group = index;
            self.file = None;
            self.cancel_confirmation();
        }
    }

    pub fn select_file(&mut self, index: usize) {
        if self
            .groups
            .get(self.group)
            .is_some_and(|group| index < group.files.len())
        {
            self.file = Some(index);
            self.cancel_confirmation();
        }
    }

    fn cancel_confirmation(&mut self) {
        self.confirming = false;
        self.batch_confirming = false;
    }

    pub fn begin_repair(&mut self) -> bool {
        if self.selected_repair().is_none() {
            return false;
        }
        self.begin_confirmation(false);
        true
    }

    pub fn begin_batch(&mut self) -> bool {
        if self.batch_count() == 0 {
            return false;
        }
        self.begin_confirmation(true);
        true
    }

    fn begin_confirmation(&mut self, batch: bool) {
        self.confirming = !batch;
        self.batch_confirming = batch;
        self.message = None;
        self.progress = None;
        self.batch_details.clear();
    }

    pub fn batch_confirming(&self) -> bool {
        self.batch_confirming
    }

    pub fn batch_details(&self) -> &[String] {
        &self.batch_details
    }
    pub fn confirming(&self) -> bool {
        self.confirming || self.batch_confirming
    }

    pub fn progress_ratio(&self) -> Option<f64> {
        let (completed, total) = self.progress.as_ref()?;
        Some(completed.load(Ordering::Relaxed) as f64 / (*total).max(1) as f64)
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}
