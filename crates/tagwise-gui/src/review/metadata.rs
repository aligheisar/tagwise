use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
};

use anyhow::{Result, anyhow, ensure};
use gpui_kit::component::{
    Disableable, Selectable, WindowExt,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
};
use gpui_kit::{Context, Entity, Render, WeakEntity, Window, prelude::*, px};
use tagwise_app::{
    ReviewTags, TagChange, TagEdit, TagTrack, Version, canonical_field, copy_tag_values,
    domain::Operation, editable_fields, plan_tag_edits, plan_tag_moves, project_tag_tracks,
    tag_values,
};

use crate::{
    desktop::{Desktop, Page},
    style::*,
};

struct TagOrganizer {
    desktop: WeakEntity<Desktop>,
    library: String,
    root: PathBuf,
    operations: Vec<Operation>,
    batch: Option<(String, Version)>,
    baseline: ReviewTags,
    tracks: Vec<TagTrack>,
    fields: Vec<&'static str>,
    field: &'static str,
    groups: BTreeMap<Option<String>, Vec<usize>>,
    selected: BTreeSet<Option<String>>,
    destination: Entity<InputState>,
    copy_field: Entity<InputState>,
    search: Entity<InputState>,
    error: Option<String>,
}

impl Desktop {
    pub(crate) fn open_tag_organizer(
        &mut self,
        from_review: bool,
        file: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            let Some(library) = self.library.as_ref() else {
                return Ok(());
            };
            let snapshot = self.app.review_library(&library.id)?;
            let mut baseline = ReviewTags::new();
            let mut paths = HashMap::new();
            let mut fields = BTreeSet::new();
            for track in snapshot
                .files
                .into_iter()
                .filter(|track| !track.missing && file.as_ref().is_none_or(|id| id == &track.id))
            {
                fields.extend(
                    editable_fields(std::path::Path::new(&track.path))
                        .iter()
                        .copied(),
                );
                paths.insert(track.id.clone(), track.path);
                baseline.insert(track.id, (track.state, track.metadata.tags));
            }
            ensure!(
                !paths.is_empty(),
                "Scan a folder containing supported tracks first"
            );
            let review = self.review.current.as_ref().filter(|_| from_review);
            let operations = review.map_or(&[][..], |review| &review.batch.operations);
            let tracks = project_tag_tracks(&paths, &baseline, operations);
            let operations = operations.to_vec();
            let root = PathBuf::from(&library.root);
            let desktop = cx.weak_entity();
            let library = library.id.clone();
            let batch = review.map(|review| (review.batch.id.clone(), review.version));
            let fields: Vec<_> = fields.into_iter().collect();
            let field = fields
                .iter()
                .copied()
                .find(|field| *field == "artist")
                .or_else(|| fields.first().copied())
                .ok_or_else(|| anyhow!("No editable tag fields"))?;
            let organizer = cx.new(|cx| {
                let mut organizer = TagOrganizer {
                    desktop,
                    library,
                    root,
                    operations,
                    batch,
                    baseline,
                    tracks,
                    fields,
                    field,
                    groups: BTreeMap::new(),
                    selected: BTreeSet::new(),
                    destination: cx.new(|cx| InputState::new(window, cx).placeholder("New value")),
                    copy_field: cx
                        .new(|cx| InputState::new(window, cx).placeholder("Copy from field")),
                    search: cx.new(|cx| InputState::new(window, cx).placeholder("Filter values")),
                    error: None,
                };
                cx.observe(&organizer.search, |_, _, cx| cx.notify())
                    .detach();
                organizer.group_values();
                organizer
            });
            window.open_dialog(cx, move |dialog, _, _| {
                dialog
                    .title("Organize tags")
                    .width(px(740.))
                    .child(organizer.clone())
            });
            Ok(())
        })();
        self.changed(result, cx);
    }
}

impl TagOrganizer {
    fn group_values(&mut self) {
        self.groups.clear();
        self.selected.clear();
        for (index, track) in self.tracks.iter().enumerate() {
            let values = tag_values(&track.projected, self.field);
            if values.is_empty() {
                self.groups.entry(None).or_default().push(index);
            } else {
                for value in values.iter().collect::<BTreeSet<_>>() {
                    self.groups
                        .entry(Some(value.clone()))
                        .or_default()
                        .push(index);
                }
            }
        }
    }

    fn stage(&self, action: Edit, cx: &mut Context<Self>) -> Result<()> {
        let mut affected = BTreeMap::<usize, BTreeSet<&str>>::new();
        for value in &self.selected {
            for &index in &self.groups[value] {
                affected.entry(index).or_default().extend(value.as_deref());
            }
        }
        let destination = self.destination.read(cx).value();
        let mut edits = match action {
            Edit::Replace => {
                plan_tag_edits(&self.tracks, self.field, affected, Some(destination.trim()))?
            }
            Edit::Clear => plan_tag_edits(&self.tracks, self.field, affected, None)?,
            Edit::Copy => {
                let source = self.copy_field.read(cx).value();
                let source = canonical_field(source.trim())?;
                ensure!(source != self.field, "Choose a different source field");
                copy_tag_values(
                    &self.tracks,
                    &affected.into_keys().collect::<Vec<_>>(),
                    self.field,
                    source,
                )?
            }
            Edit::Move => affected
                .into_keys()
                .map(|index| {
                    let track = &self.tracks[index];
                    let current = tag_values(&track.projected, self.field);
                    TagEdit {
                        track: index,
                        before: current.to_vec(),
                        after: current.to_vec(),
                        depends_on_pending: current != tag_values(&track.accepted, self.field),
                        destination: None,
                    }
                })
                .collect(),
        };
        if matches!(action, Edit::Move) {
            let artist = destination.trim();
            let artist = if artist.is_empty() {
                ensure!(
                    self.selected.len() == 1,
                    "Select one artist or enter the destination artist"
                );
                self.selected
                    .first()
                    .and_then(Option::as_deref)
                    .ok_or_else(|| anyhow!("Enter the destination artist"))?
            } else {
                artist
            };
            let paths = plan_tag_moves(
                &self.root,
                &self.operations,
                artist,
                self.field,
                &self.tracks,
                &edits,
            )?;
            for (edit, destination) in edits.iter_mut().zip(paths) {
                edit.destination = destination;
            }
            edits.retain(|edit| edit.destination.is_some());
        }
        let changes = edits
            .into_iter()
            .map(|edit| {
                let track = &self.tracks[edit.track];
                TagChange {
                    file_id: track.id.clone(),
                    path: track.path.clone(),
                    expected: self.baseline[&track.id].0.clone(),
                    field: self.field.into(),
                    values: (edit.destination.is_none() || edit.before != edit.after)
                        .then_some(edit.after),
                    depends_on_pending: edit.depends_on_pending,
                    destination: edit.destination,
                }
            })
            .collect();
        self.desktop.update(cx, |desktop, cx| {
            ensure!(!desktop.busy(), "Wait for the current task to finish");
            ensure!(
                desktop
                    .library
                    .as_ref()
                    .is_some_and(|library| library.id == self.library),
                "The selected library changed"
            );
            let existing = self
                .batch
                .as_ref()
                .map(|(id, version)| {
                    desktop
                        .review
                        .current
                        .as_ref()
                        .filter(|review| review.batch.id == *id && review.version == *version)
                        .map(|review| (&review.batch, *version))
                        .ok_or_else(|| anyhow!("The review changed"))
                })
                .transpose()?;
            let staged = desktop.app.stage_tag_changes(
                &self.library,
                existing,
                changes,
                desktop.app.initial_review()?,
            )?;
            desktop.page = Page::Review;
            desktop.refresh_reviews(Some(&staged.batch.id), cx)?;
            cx.notify();
            Ok(())
        })?
    }

    fn find_variants(&mut self, cx: &mut Context<Self>) {
        let mut candidates = BTreeMap::<String, Vec<String>>::new();
        for value in self.groups.keys().flatten() {
            let key: String = value
                .chars()
                .filter(|ch| ch.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            if !key.is_empty() {
                candidates.entry(key).or_default().push(value.clone());
            }
        }
        let groups: Vec<BTreeSet<Option<String>>> = candidates
            .into_values()
            .filter(|values| values.len() > 1)
            .map(|values| values.into_iter().map(Some).collect())
            .collect();
        if !groups.is_empty() {
            let next = groups
                .iter()
                .position(|values| values == &self.selected)
                .map_or(0, |index| (index + 1) % groups.len());
            self.selected = groups[next].clone();
            self.error = None;
        } else {
            self.error = Some("No case, spacing, or punctuation variants found".into());
        }
        cx.notify();
    }

    fn apply_edit(&mut self, action: Edit, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.stage(action, cx) {
            self.error = Some(format!("{error:#}"));
            cx.notify();
        } else {
            window.close_dialog(cx);
        }
    }
}

#[derive(Clone, Copy)]
enum Edit {
    Replace,
    Clear,
    Copy,
    Move,
}

impl Render for TagOrganizer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search = self.search.read(cx).value().to_lowercase();
        column()
            .gap_3()
            .child(
                row()
                    .gap_3()
                    .child(
                        Input::new(&self.search)
                            .aria_label("Filter values")
                            .flex_1(),
                    )
                    .child(label(format!("{} values selected", self.selected.len())))
                    .child(
                        Button::new("tag-variants")
                            .ghost()
                            .label("Find variants")
                            .on_click(cx.listener(|this, _, _, cx| this.find_variants(cx))),
                    ),
            )
            .child(
                row()
                    .items_stretch()
                    .gap_3()
                    .h(px(270.))
                    .child(
                        scroll("tag-fields")
                            .w(px(175.))
                            .flex_none()
                            .gap_1()
                            .children(self.fields.iter().map(|&field| {
                                Button::new(field)
                                    .ghost()
                                    .label(field)
                                    .selected(self.field == field)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.field = field;
                                        this.group_values();
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        scroll("tag-values").gap_1().children(
                            self.groups
                                .iter()
                                .filter(|(value, _)| {
                                    value
                                        .as_deref()
                                        .unwrap_or("Missing value")
                                        .to_lowercase()
                                        .contains(&search)
                                })
                                .take(400)
                                .map(|(value, tracks)| {
                                    let key = value.clone();
                                    let title = value.as_deref().unwrap_or("Missing value");
                                    Button::new(format!("tag:{value:?}"))
                                        .outline()
                                        .justify_start()
                                        .label(format!("{title} · {}", tracks.len()))
                                        .selected(self.selected.contains(value))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !this.selected.remove(&key) {
                                                this.selected.insert(key.clone());
                                            }
                                            cx.notify();
                                        }))
                                }),
                        ),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        Input::new(&self.destination)
                            .aria_label("New value")
                            .flex_1(),
                    )
                    .child(
                        Button::new("tag-replace")
                            .primary()
                            .label("Stage replacement")
                            .disabled(self.selected.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_edit(Edit::Replace, window, cx)
                            })),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        Input::new(&self.copy_field)
                            .aria_label("Copy from field")
                            .flex_1(),
                    )
                    .child(
                        Button::new("tag-copy")
                            .outline()
                            .label("Stage copy")
                            .disabled(self.selected.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_edit(Edit::Copy, window, cx)
                            })),
                    )
                    .child(
                        Button::new("tag-clear")
                            .outline()
                            .label("Stage removal")
                            .disabled(self.selected.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_edit(Edit::Clear, window, cx)
                            })),
                    ),
            )
            .when(matches!(self.field, "artist" | "album_artist"), |view| {
                view.child(
                    Button::new("tag-move")
                        .outline()
                        .label("Stage artist folder moves")
                        .disabled(self.selected.is_empty())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.apply_edit(Edit::Move, window, cx)
                        })),
                )
            })
            .when_some(self.error.clone(), |view, error| view.child(label(error)))
    }
}
