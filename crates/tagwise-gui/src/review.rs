mod assistant;
mod metadata;
mod revisions;
pub(crate) use assistant::AssistantView;

use std::{cell::RefCell, collections::HashMap, path::Path, rc::Rc};

use anyhow::{Context as _, Result, anyhow};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable, WindowExt,
    button::{Button, ButtonVariant, ButtonVariants},
    input::{Input, InputState},
    list::ListItem,
    menu::{DropdownMenu, PopupMenuItem},
    toolbar::{Toolbar, ToolbarGroup},
    tree::TreeItem,
};
use gpui_kit::{Context, Div, Entity, SharedString, Window, div, prelude::*, px};
use tagwise_app::{
    ApplyEvent, BatchDetail, HistorySummary, InitialReview, ReviewBatch, ReviewDecision,
    ReviewTags,
    domain::{BatchNotice, Operation, OperationKind, ReviewStatus},
    effective_proposals, has_accepted_operations, renamer_title_inputs, rollback_available,
};

use crate::{
    desktop::{Desktop, Job, Page, batch_status, progress_sink},
    path_tree::view_tabs,
    style::*,
};

#[derive(Default)]
pub struct ReviewView {
    batches: Vec<String>,
    current: Option<ReviewBatch>,
    selected: Option<usize>,
    draft: Option<ProposalDraft>,
    visible: Vec<usize>,
    effects: Option<ReviewTags>,
    title_inputs: HashMap<usize, usize>,
    table_view: bool,
}

struct ProposalDraft {
    index: usize,
    kind: OperationKind,
    fields: Vec<(String, Entity<InputState>)>,
    added: bool,
}

#[derive(Default)]
pub struct HistoryView {
    summary: Option<HistorySummary>,
    selected: Option<BatchDetail>,
    operation: Option<usize>,
}

impl Desktop {
    pub fn confirm(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        title: &str,
        detail: &str,
        action: &str,
        run: impl FnOnce(&mut Self, &mut Context<Self>) -> Result<()> + 'static,
    ) {
        let entity = cx.weak_entity();
        let title = title.to_owned();
        let detail = detail.to_owned();
        let action = action.to_owned();
        let run = Rc::new(RefCell::new(Some(run)));
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let entity = entity.clone();
            let run = Rc::clone(&run);
            dialog
                .confirm()
                .title(title.clone())
                .description(detail.clone())
                .ok_text(action.clone())
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    if let Some(run) = run.borrow_mut().take() {
                        let _ = entity.update(cx, |this, cx| {
                            let result = if this.busy() {
                                Err(anyhow!("Wait for the current task to finish"))
                            } else {
                                run(this, cx)
                            };
                            this.changed(result, cx);
                        });
                    }
                    true
                })
        });
    }

    pub fn confirm_remove_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(library) = &self.library else { return };
        let id = library.id.clone();
        let detail = format!(
            "Remove {} from the library picker? Its music files will stay on disk.",
            library.root
        );
        self.confirm(
            window,
            cx,
            "Remove music folder?",
            &detail,
            "Remove folder",
            move |this, cx| {
                this.app.remove_library(&id)?;
                this.libraries = this.app.libraries()?;
                if let Some(selected) = this.app.selected_library()? {
                    this.activate_folder(selected, cx);
                } else {
                    this.library = None;
                    this.library_view.clear_selection();
                    this.review = Default::default();
                    this.history = Default::default();
                    this.notice = "Folder removed from Tagwise".into();
                }
                Ok(())
            },
        );
    }

    pub fn refresh_reviews(
        &mut self,
        preferred: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let Some(library) = &self.library else {
            self.review = Default::default();
            return Ok(());
        };
        let batches = self.app.prepared_batches(&library.id)?;
        let current = self
            .review
            .current
            .as_ref()
            .map(|review| review.batch.id.as_str());
        let next = preferred
            .or(current)
            .filter(|id| batches.iter().any(|entry| entry == id))
            .or_else(|| batches.first().map(String::as_str));
        let snapshot = next
            .map(|id| self.app.review_batch(&library.id, id))
            .transpose()?;
        let same_batch = snapshot.as_ref().map(|next| &next.batch.id)
            == self
                .review
                .current
                .as_ref()
                .map(|previous| &previous.batch.id);
        if !same_batch {
            self.review.effects = None;
        }
        let same_revision = snapshot
            .as_ref()
            .zip(self.review.current.as_ref())
            .is_some_and(|(next, previous)| {
                next.batch.id == previous.batch.id && next.version == previous.version
            });
        if !same_revision {
            self.assistant.attention.clear();
            self.review.selected = None;
            self.review.draft = None;
        }
        self.review.batches = batches;
        self.review.current = snapshot;
        self.update_proposal_grid(cx);
        self.refresh_conversation(cx)?;
        Ok(())
    }

    pub fn review_page(&self, cx: &mut Context<Self>) -> Div {
        let Some(review) = &self.review.current else {
            return card(cx).flex_1().child(
                empty_state(
                    "No proposals to review",
                    "Run a producer pipeline to create a batch.",
                    Some(Page::Review.icon()),
                )
                .child(
                    Button::new("open-producers")
                        .outline()
                        .label("Open Producers")
                        .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Producers, cx))),
                ),
            );
        };
        let locked = self.busy() || self.review.draft.is_some();
        let accepted = review
            .batch
            .operations
            .iter()
            .filter(|op| op.review == ReviewStatus::Accepted)
            .count();
        let position = self
            .review
            .batches
            .iter()
            .position(|id| id == &review.batch.id)
            .unwrap_or_default();
        let operations = &review.batch.operations;
        column()
            .flex_1()
            .gap_3()
            .child(
                Toolbar::new("review-toolbar")
                    .child(
                        ToolbarGroup::new("review-batch-navigation")
                            .label("Review batches")
                            .child(
                                Button::new("older-review")
                                    .icon(IconName::ChevronLeft)
                                    .tooltip("Older batch")
                                    .accessibility_label("Older batch")
                                    .disabled(locked || position + 1 >= self.review.batches.len())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.switch_review(position + 1, cx)
                                    })),
                            )
                            .child(
                                Button::new("newer-review")
                                    .icon(IconName::ChevronRight)
                                    .tooltip("Newer batch")
                                    .accessibility_label("Newer batch")
                                    .disabled(locked || position == 0)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.switch_review(position.saturating_sub(1), cx)
                                    })),
                            ),
                    )
                    .content(div().flex_1().child(label(format!(
                        "Batch {} of {} · {accepted} accepted",
                        position + 1,
                        self.review.batches.len()
                    ))))
                    .content(self.review_tools(locked, cx))
                    .content(
                        Button::new("assistant")
                            .outline()
                            .icon(IconName::Bot)
                            .label("Assistant")
                            .selected(self.assistant.visible)
                            .disabled(!self.ai_enabled())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_assistant(cx))),
                    )
                    .content(
                        Button::new("apply")
                            .primary()
                            .icon(IconName::Check)
                            .label(match accepted {
                                0 => "Apply changes".into(),
                                1 => "Apply 1 change".into(),
                                count => format!("Apply {count} changes"),
                            })
                            .disabled(locked || !has_accepted_operations(&review.batch))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.confirm_apply(window, cx)),
                            ),
                    ),
            )
            .child(detail_split(
                "review-split",
                card(cx)
                    .flex_1()
                    .child(
                        table_row(cx)
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    panel_title(format!(
                                        "Proposals ({})",
                                        self.review.visible.len()
                                    ))
                                    .truncate(),
                                ),
                            )
                            .child(
                                Button::new("effective-proposals")
                                    .ghost()
                                    .label(if self.review.effects.is_some() {
                                        "Show all"
                                    } else {
                                        "Show effects"
                                    })
                                    .disabled(locked || operations.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let result = this.toggle_effects(cx);
                                        this.changed(result, cx);
                                    })),
                            )
                            .child(self.batch_decisions(locked, accepted, operations.len(), cx))
                            .when(self.review.table_view, |header| {
                                header.child(self.proposals.columns_menu("proposal-columns"))
                            })
                            .child(view_tabs(
                                "proposals-view",
                                self.review.table_view,
                                cx.listener(|this, index: &usize, _, cx| {
                                    this.set_proposal_view(*index == 1, cx)
                                }),
                            )),
                    )
                    .child(if operations.is_empty() {
                        empty("No proposed changes", "Check batch notices for details.")
                            .into_any_element()
                    } else if self.review.visible.is_empty() {
                        empty(
                            "No effective proposals",
                            "Show all proposals to see the rest of the batch.",
                        )
                        .into_any_element()
                    } else if self.review.table_view {
                        self.proposals.render("Proposals").into_any_element()
                    } else {
                        self.review_tree.render().into_any_element()
                    }),
                if self.assistant.visible && self.ai_enabled() {
                    self.assistant_panel(cx)
                } else {
                    self.proposal_inspector(review, locked, cx)
                },
                335.,
            ))
    }

    fn review_tools(&self, locked: bool, cx: &Context<Self>) -> impl IntoElement {
        let desktop = cx.weak_entity();
        Button::new("review-tools")
            .outline()
            .icon(IconName::Ellipsis)
            .label("Review tools")
            .disabled(locked)
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                let (tags, revisions, reload) = (desktop.clone(), desktop.clone(), desktop.clone());
                menu.item(
                    PopupMenuItem::new("Organize tags")
                        .icon(IconName::Replace)
                        .on_click(move |_, window, cx| {
                            let _ = tags.update(cx, |this, cx| {
                                this.open_tag_organizer(true, None, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Revisions")
                        .icon(IconName::Clock)
                        .on_click(move |_, window, cx| {
                            let _ = revisions.update(cx, |this, cx| {
                                this.open_revisions(false, window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Reload batch")
                        .icon(IconName::RefreshCw)
                        .on_click(move |_, _, cx| {
                            let _ = reload.update(cx, |this, cx| {
                                let result = this.refresh_reviews(None, cx);
                                this.changed(result, cx);
                            });
                        }),
                )
            })
    }

    fn batch_decisions(
        &self,
        locked: bool,
        accepted: usize,
        operations: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let desktop = cx.weak_entity();
        Button::new("batch-decisions")
            .ghost()
            .icon(IconName::Ellipsis)
            .tooltip("Batch decisions")
            .accessibility_label("Batch decisions")
            .disabled(locked || operations == 0)
            .dropdown_menu(move |menu, _, _| {
                [
                    ("Accept entire batch", true, accepted == operations),
                    ("Reject entire batch", false, false),
                ]
                .into_iter()
                .fold(menu, |menu, (label, accept, disabled)| {
                    let desktop = desktop.clone();
                    menu.item(PopupMenuItem::new(label).disabled(disabled).on_click(
                        move |_, _, cx| {
                            let _ = desktop.update(cx, |this, cx| {
                                let decision = if accept {
                                    ReviewDecision::Accept
                                } else {
                                    ReviewDecision::Reject
                                };
                                this.decide(None, decision, cx);
                            });
                        },
                    ))
                })
            })
    }

    fn scope_decisions(&self, index: usize, cx: &Context<Self>) -> impl IntoElement {
        let desktop = cx.weak_entity();
        Button::new("scope-decisions")
            .outline()
            .label("File and folder decisions")
            .dropdown_menu(move |menu, _, _| {
                [
                    ("Accept file", false, true),
                    ("Reject file", false, false),
                    ("Accept folder", true, true),
                    ("Reject folder", true, false),
                ]
                .into_iter()
                .fold(menu, |menu, (label, folder, accept)| {
                    let desktop = desktop.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let _ = desktop.update(cx, |this, cx| {
                            let decision = if accept {
                                ReviewDecision::Accept
                            } else {
                                ReviewDecision::Reject
                            };
                            this.decide_scope(index, folder, decision, cx);
                        });
                    }))
                })
            })
    }

    fn proposal_inspector(
        &self,
        review: &ReviewBatch,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = self
            .review
            .draft
            .as_ref()
            .map(|draft| draft.index)
            .or(self.review.selected)
            .and_then(|index| review.batch.operations.get(index).map(|op| (index, op)));
        card(cx)
            .flex_1()
            .child(table_row(cx).child(panel_title("Proposal details")))
            .child(
                scroll("proposal-details")
                    .p_3()
                    .gap_3()
                    .when_some(selected, |view, (_, op)| {
                        view.child(operation_details(op, cx))
                    })
                    .when_some(
                        selected.and_then(|(index, _)| {
                            renamer_title_inputs(&review.batch.operations)
                                .get(&index)
                                .and_then(|&source| review.batch.operations.get(source))
                        }),
                        |view, source| {
                            view.child(panel_title("Title proposal used by Renamer"))
                                .child(operation_details(source, cx))
                        },
                    )
                    .when_some(selected.filter(|_| !locked), |view, (index, op)| {
                        view.child(
                            row()
                                .gap_1()
                                .flex_wrap()
                                .child(self.scope_decisions(index, cx))
                                .when(op.file_id.is_some(), |row| {
                                    row.child(
                                        Button::new("add-tag-proposal")
                                            .outline()
                                            .label("Add tag proposal")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.edit_kind(
                                                    index,
                                                    OperationKind::UpdateTags {
                                                        tags: [("title".into(), Vec::new())].into(),
                                                    },
                                                    true,
                                                    window,
                                                    cx,
                                                )
                                            })),
                                    )
                                })
                                .when(tagwise_app::is_review_producer(&op.producer_id), |row| {
                                    row.child(
                                        Button::new("remove-manual-proposal")
                                            .ghost()
                                            .label("Remove proposal")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(review) = &mut this.review.current {
                                                    let result = this
                                                        .app
                                                        .remove_manual_proposal(
                                                            &mut review.batch,
                                                            review.version,
                                                            index,
                                                        )
                                                        .map(|version| review.version = version);
                                                    if result.is_ok() {
                                                        this.review.selected = None;
                                                        this.update_proposal_grid(cx);
                                                    }
                                                    this.changed(result, cx);
                                                }
                                            })),
                                    )
                                }),
                        )
                    })
                    .when_some(self.review.draft.as_ref(), |view, draft| {
                        view.children(draft.fields.iter().map(|(field, input)| {
                            column()
                                .gap_1()
                                .child(label(field.clone()))
                                .child(Input::new(input).aria_label(field.clone()))
                        }))
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    Button::new("cancel-proposal-edit")
                                        .outline()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.review.draft = None;
                                            this.changed(Ok(()), cx);
                                        })),
                                )
                                .child(
                                    Button::new("save-proposal-edit")
                                        .primary()
                                        .label("Save edit")
                                        .disabled(self.busy())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let result = this.save_proposal(cx);
                                            this.changed(result, cx);
                                        })),
                                ),
                        )
                    })
                    .when_some(
                        selected.filter(|_| self.review.draft.is_none()),
                        |view, (index, op)| {
                            view.child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        Button::new("accept-proposal")
                                            .primary()
                                            .label("Accept")
                                            .disabled(locked || op.review == ReviewStatus::Accepted)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.decide(Some(index), ReviewDecision::Accept, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("reject-proposal")
                                            .outline()
                                            .label("Reject")
                                            .disabled(locked || op.review == ReviewStatus::Rejected)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.decide(Some(index), ReviewDecision::Reject, cx)
                                            })),
                                    )
                                    .when(op.review == ReviewStatus::Accepted, |row| {
                                        row.child(
                                            Button::new("reset-proposal")
                                                .outline()
                                                .label("Reset")
                                                .disabled(locked)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.decide(
                                                        Some(index),
                                                        ReviewDecision::Toggle(
                                                            InitialReview::Pending,
                                                        ),
                                                        cx,
                                                    );
                                                })),
                                        )
                                    })
                                    .when(
                                        !matches!(
                                            op.kind,
                                            OperationKind::UpdateArtwork { .. }
                                                | OperationKind::RemoveArtwork {}
                                        ),
                                        |row| {
                                            row.child(
                                                Button::new("edit-proposal")
                                                    .outline()
                                                    .label("Edit")
                                                    .disabled(locked)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.edit_proposal(index, window, cx)
                                                        },
                                                    )),
                                            )
                                        },
                                    ),
                            )
                        },
                    )
                    .when(selected.is_none(), |view| {
                        view.child(label("Select a proposal to inspect its changes."))
                    })
                    .children(review.notices.iter().filter_map(|notice| {
                        match notice {
                            BatchNotice::Message(message) => Some(label(message.clone())),
                            BatchNotice::Placement(notice) => {
                                Some(label(format!("{} · {}", notice.source, notice.reason)))
                            }
                            BatchNotice::Evidence(evidence) => selected
                                .filter(|(_, op)| op.id == evidence.operation_id)
                                .map(|_| label(evidence.reason.clone())),
                        }
                    })),
            )
    }

    pub fn select_proposal(&mut self, row: Option<usize>) {
        self.review.selected = row.and_then(|row| self.review.visible.get(row).copied());
    }

    fn toggle_effects(&mut self, cx: &mut Context<Self>) -> Result<()> {
        if self.review.effects.take().is_none()
            && let Some(review) = &self.review.current
        {
            self.review.effects = Some(
                self.app
                    .review_library(&review.batch.library_id)?
                    .files
                    .into_iter()
                    .map(|file| (file.id, (file.state, file.metadata.tags)))
                    .collect(),
            );
        }
        self.update_proposal_grid(cx);
        Ok(())
    }

    pub(crate) fn select_tree_proposal(&mut self, item: &str, cx: &mut Context<Self>) {
        if self.review.table_view {
            return;
        }
        let source = item.strip_prefix("proposal:").and_then(|id| {
            let review = self.review.current.as_ref()?;
            self.review
                .visible
                .iter()
                .position(|&index| review.batch.operations[index].id == id)
        });
        let previous = self.review.selected;
        self.select_proposal(source);
        if self.review.selected != previous {
            if let Some(source) = source {
                self.proposals.reveal(source, cx);
            } else {
                self.proposals.clear_selection(cx);
            }
            cx.notify();
        }
    }

    fn set_proposal_view(&mut self, table_view: bool, cx: &mut Context<Self>) {
        self.review.table_view = table_view;
        if !table_view
            && let Some(index) = self.review.selected
            && let Some(review) = &self.review.current
            && let Some(op) = review.batch.operations.get(index)
        {
            self.review_tree
                .reveal(format!("proposal:{}", op.id).into(), cx);
        }
        cx.notify();
    }

    fn update_proposal_grid(&mut self, cx: &mut Context<Self>) {
        self.review.visible.clear();
        let Some(review) = self.review.current.as_ref() else {
            self.proposals.replace(Vec::new(), None, cx);
            return;
        };
        let batch = &review.batch;
        self.review.title_inputs = renamer_title_inputs(&batch.operations);
        self.review.visible.extend(0..batch.operations.len());
        if let Some(tags) = &self.review.effects {
            let mut files = HashMap::<&str, Vec<usize>>::new();
            for (index, op) in batch.operations.iter().enumerate() {
                files
                    .entry(op.file_id.as_deref().unwrap_or(&op.target))
                    .or_default()
                    .push(index);
            }
            let inputs = &self.review.title_inputs;
            let effects: std::collections::HashSet<_> = files
                .values()
                .flat_map(|indices| effective_proposals(batch, indices, tags, inputs))
                .collect();
            self.review.visible.retain(|&index| {
                effects.contains(&index) && batch.operations[index].review != ReviewStatus::Rejected
            });
        }
        let rows = self
            .review
            .visible
            .iter()
            .map(|&index| {
                let op = &batch.operations[index];
                [
                    op.target.clone().into(),
                    operation_name(&op.kind).into(),
                    review_status(&op.review).into(),
                ]
            })
            .collect();
        let selected = self
            .review
            .visible
            .iter()
            .position(|&index| Some(index) == self.review.selected);
        if selected.is_none() {
            self.review.selected = None;
        }
        self.review_tree.replace(
            "All proposals",
            self.review.visible.iter().map(|&index| {
                let op = &batch.operations[index];
                let folder = matches!(
                    op.kind,
                    OperationKind::MoveDirectory { .. } | OperationKind::RenameDirectory { .. }
                );
                let entry = TreeItem::new(
                    format!("proposal:{}", op.id),
                    format!(
                        "{} · {}",
                        operation_name(&op.kind),
                        review_status(&op.review)
                    ),
                );
                (op.target.as_str(), folder, Some(entry))
            }),
            self.review
                .selected
                .map(|index| format!("proposal:{}", batch.operations[index].id).into()),
            false,
            cx,
        );
        self.proposals.replace(rows, selected, cx);
    }

    fn decide_scope(
        &mut self,
        index: usize,
        folder: bool,
        decision: ReviewDecision,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.review.current.as_ref() else {
            return;
        };
        let Some(selected) = review.batch.operations.get(index) else {
            return;
        };
        let target = Path::new(&selected.target);
        let scope = if matches!(
            selected.kind,
            OperationKind::RenameDirectory { .. } | OperationKind::MoveDirectory { .. }
        ) {
            target
        } else {
            target.parent().unwrap_or(Path::new(""))
        };
        let indices: Vec<_> = review
            .batch
            .operations
            .iter()
            .enumerate()
            .filter_map(|(index, op)| {
                (if folder {
                    Path::new(&op.target).starts_with(scope)
                } else {
                    op.target == selected.target
                        || (selected.file_id.is_some() && op.file_id == selected.file_id)
                })
                .then_some(index)
            })
            .collect();
        self.save_decisions(&indices, decision, cx);
    }

    fn switch_review(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.review.batches.get(index).cloned() {
            let result = self.refresh_reviews(Some(&id), cx);
            self.changed(result, cx);
        }
    }

    fn decide(&mut self, index: Option<usize>, decision: ReviewDecision, cx: &mut Context<Self>) {
        if let Some(review) = &self.review.current {
            let indices = index.map_or_else(
                || (0..review.batch.operations.len()).collect(),
                |index| vec![index],
            );
            self.save_decisions(&indices, decision, cx);
        }
    }

    fn save_decisions(
        &mut self,
        indices: &[usize],
        decision: ReviewDecision,
        cx: &mut Context<Self>,
    ) {
        if let Some(review) = &mut self.review.current {
            let result = self
                .app
                .review_operations(&mut review.batch, review.version, indices, decision)
                .map(|version| review.version = version);
            if result.is_ok() {
                self.update_proposal_grid(cx);
            }
            self.changed(result, cx);
        }
    }

    fn edit_proposal(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(op) = self
            .review
            .current
            .as_ref()
            .and_then(|review| review.batch.operations.get(index))
        else {
            return;
        };
        self.edit_kind(index, op.kind.clone(), false, window, cx);
    }

    fn edit_kind(
        &mut self,
        index: usize,
        kind: OperationKind,
        added: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let values = match &kind {
            OperationKind::UpdateTags { tags } => vec![(
                "Tags (field names and value lists)".into(),
                serde_json::to_string(tags).unwrap_or_default(),
            )],
            OperationKind::RemoveTags { fields } => vec![(
                "Fields to remove (JSON list)".into(),
                serde_json::to_string(fields).unwrap_or_default(),
            )],
            OperationKind::RenameFile { destination }
            | OperationKind::MoveFile { destination, .. }
            | OperationKind::RenameDirectory { destination }
            | OperationKind::MoveDirectory { destination } => {
                vec![("Destination".into(), destination.clone())]
            }
            _ => return,
        };
        let fields = values
            .into_iter()
            .map(|(name, value)| {
                (
                    name,
                    cx.new(|cx| InputState::new(window, cx).default_value(value)),
                )
            })
            .collect();
        self.review.draft = Some(ProposalDraft {
            index,
            kind,
            fields,
            added,
        });
        cx.notify();
    }

    fn save_proposal(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let (Some(draft), Some(review)) = (&self.review.draft, &mut self.review.current) else {
            return Ok(());
        };
        let mut kind = draft.kind.clone();
        let mut values = draft.fields.iter().map(|(_, input)| input.read(cx).value());
        match &mut kind {
            OperationKind::UpdateTags { tags } => {
                *tags = serde_json::from_str(&values.next().unwrap())
                    .context("Enter an object mapping tag fields to lists of strings")?;
            }
            OperationKind::RemoveTags { fields } => {
                *fields = serde_json::from_str(&values.next().unwrap())
                    .context("Enter a JSON list of field names")?;
            }
            OperationKind::RenameFile { destination }
            | OperationKind::MoveFile { destination, .. }
            | OperationKind::RenameDirectory { destination }
            | OperationKind::MoveDirectory { destination } => {
                *destination = values.next().unwrap().trim().into();
            }
            _ => return Ok(()),
        }
        let mut candidate = review.batch.operations[draft.index].clone();
        candidate.kind = kind.clone();
        candidate.validate().map_err(|error| anyhow!("{error}"))?;
        if draft.added {
            let (index, version) = self.app.add_manual_proposal(
                &mut review.batch,
                review.version,
                draft.index,
                kind,
                InitialReview::Pending,
            )?;
            review.version = version;
            self.review.selected = Some(index);
        } else {
            review.version = self.app.edit_proposal(
                &mut review.batch,
                review.version,
                draft.index,
                kind,
                InitialReview::Pending,
            )?;
        }
        self.review.draft = None;
        self.update_proposal_grid(cx);
        Ok(())
    }

    fn confirm_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &self.review.current else {
            return;
        };
        let version = review.version;
        let batch = review.batch.clone();
        let accepted = batch
            .operations
            .iter()
            .filter(|op| op.review == ReviewStatus::Accepted)
            .count();
        let detail = format!("Apply {accepted} accepted operations to the files in this library?");
        self.confirm(
            window,
            cx,
            "Apply accepted changes?",
            &detail,
            "Apply changes",
            move |this, cx| {
                *this.progress.lock().unwrap() = "Applying accepted changes…".into();
                let report = progress_sink(&this.progress);
                let id = batch.id.clone();
                let worker =
                    this.app
                        .start_apply(batch, Some(version), move |event| match event {
                            ApplyEvent::Started(op) => report(format!("Applying {}", op.target)),
                            ApplyEvent::Recorded { operation, detail } => {
                                report(format!("{} · {detail}", operation.target))
                            }
                        })?;
                this.job = Some(Job::Apply { batch: id, worker });
                this.watch(cx);
                Ok(())
            },
        );
    }

    pub fn select_recorded(&mut self, row: Option<usize>) {
        self.history.operation = row;
    }

    pub fn refresh_history(
        &mut self,
        preferred: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let Some(library) = &self.library else {
            self.history = Default::default();
            return Ok(());
        };
        let summary = self.app.history(&library.id);
        let id = preferred
            .or_else(|| {
                self.history
                    .selected
                    .as_ref()
                    .map(|detail| detail.batch.id.as_str())
            })
            .filter(|id| summary.batches.iter().any(|(entry, _, _)| entry == id))
            .or_else(|| summary.batches.first().map(|(id, _, _)| id.as_str()));
        self.history.selected = id.map(|id| self.app.history_detail(id)).transpose()?;
        self.history.summary = Some(summary);
        self.history.operation = None;
        let rows = self
            .history
            .selected
            .as_ref()
            .map(|detail| {
                detail
                    .batch
                    .operations
                    .iter()
                    .map(|op| {
                        [
                            op.target.clone().into(),
                            operation_name(&op.kind).into(),
                            execution_status(&op.execution).into(),
                        ]
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.recorded.replace(rows, None, cx);
        Ok(())
    }

    pub fn history_page(&self, cx: &mut Context<Self>) -> Div {
        let Some(summary) = &self.history.summary else {
            return card(cx).flex_1().child(empty(
                "No history loaded",
                "Open a music folder to see its past operations.",
            ));
        };
        let selected = self.history.selected.as_ref();
        column()
            .flex_1()
            .gap_2()
            .when_some(summary.warning.clone(), |view, warning| {
                view.child(label(warning))
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(
                        card(cx)
                            .w(px(250.))
                            .flex_shrink_0()
                            .child(
                                table_row(cx)
                                    .justify_between()
                                    .child(panel_title(format!(
                                        "Batches ({})",
                                        summary.batches.len()
                                    )))
                                    .child(
                                        Button::new("reload-history")
                                            .ghost()
                                            .icon(IconName::RefreshCw)
                                            .accessibility_label("Reload history")
                                            .tooltip("Reload history")
                                            .disabled(self.busy())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let result = this.refresh_history(None, cx);
                                                this.changed(result, cx);
                                            })),
                                    ),
                            )
                            .child(scroll("history-batches").p_2().gap_1().children(
                                summary.batches.iter().map(|(id, status, time)| {
                                    let batch = id.clone();
                                    let mut status = status.replace('_', " ");
                                    if let Some(first) = status.get_mut(..1) {
                                        first.make_ascii_uppercase();
                                    }
                                    ListItem::new(SharedString::from(id.clone()))
                                        .tab_index(0)
                                        .accessibility_label(format!(
                                            "{status}, {}",
                                            history_time(time)
                                        ))
                                        .selected(
                                            selected.is_some_and(|detail| detail.batch.id == *id),
                                        )
                                        .child(
                                            column()
                                                .min_w_0()
                                                .py_1()
                                                .gap_1()
                                                .child(panel_title(status).truncate())
                                                .child(
                                                    label(history_time(time))
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground),
                                                ),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let result = this.refresh_history(Some(&batch), cx);
                                            this.changed(result, cx);
                                        }))
                                }),
                            )),
                    )
                    .child(match selected {
                        Some(detail) => self.history_batch(summary, detail, cx),
                        None => card(cx).flex_1().child(empty(
                            "No recorded batches",
                            "Applied changes and rollbacks will appear here.",
                        )),
                    }),
            )
    }

    fn history_batch(
        &self,
        summary: &HistorySummary,
        detail: &BatchDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let batch = &detail.batch;
        let outcomes = summary.outcomes.get(&batch.id).into_iter().flatten();
        let operation = self
            .history
            .operation
            .and_then(|index| batch.operations.get(index));
        let timestamp = summary.batches.iter().find(|(id, _, _)| id == &batch.id);
        card(cx)
            .flex_1()
            .child(
                row()
                    .p_4()
                    .gap_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        column()
                            .flex_1()
                            .gap_1()
                            .child(heading(batch_status(&batch.status)))
                            .when_some(timestamp, |view, (_, _, time)| {
                                view.child(
                                    label(history_time(time))
                                        .text_color(cx.theme().muted_foreground),
                                )
                            }),
                    )
                    .child(
                        Button::new("history-revisions")
                            .outline()
                            .label("Revisions")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_revisions(true, window, cx)
                            })),
                    )
                    .child(
                        Button::new("rollback-batch")
                            .outline()
                            .icon(IconName::Undo2)
                            .label("Undo batch…")
                            .disabled(self.busy() || !rollback_available(batch, None))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_rollback(None, window, cx)
                            })),
                    ),
            )
            .child(
                table_row(cx)
                    .child(div().flex_1().min_w_0().child(panel_title(format!(
                        "{} operations",
                        batch.operations.len(),
                    ))))
                    .children(outcomes.map(|(status, count)| {
                        label(format!("{count} {}", status.replace('_', " ")))
                            .text_color(cx.theme().muted_foreground)
                    }))
                    .child(self.recorded.columns_menu("history-columns")),
            )
            .child(self.recorded.render("Recorded operations"))
            .child(
                row()
                    .h(px(48.))
                    .flex_shrink_0()
                    .px_4()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        label(
                            operation
                                .map_or("Select an operation to inspect it", |op| &op.target)
                                .to_owned(),
                        )
                        .flex_1()
                        .truncate()
                        .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        Button::new("history-operation-details")
                            .outline()
                            .label("View details")
                            .disabled(operation.is_none())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_history_operation(window, cx);
                            })),
                    ),
            )
    }

    fn open_history_operation(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.history.selected else {
            return;
        };
        let Some(op) = self
            .history
            .operation
            .and_then(|index| detail.batch.operations.get(index))
        else {
            return;
        };
        let op = op.clone();
        let events: Vec<_> = detail
            .events
            .iter()
            .filter(|event| event.operation_id == op.id)
            .map(|event| {
                (
                    format!("{} · {}", history_time(&event.created_at), event.event),
                    history_event_detail(&event.details),
                )
            })
            .collect();
        let desktop = cx.weak_entity();
        let can_undo = !self.busy() && rollback_available(&detail.batch, Some(&op.id));
        window.open_dialog(cx, move |dialog, _, cx| {
            let desktop = desktop.clone();
            let id = op.id.clone();
            dialog
                .title("Recorded change")
                .width(px(600.))
                .child(
                    column().h(px(310.)).child(
                        scroll("recorded-operation-details")
                            .gap_3()
                            .child(panel_title(execution_status(&op.execution)))
                            .child(operation_details(&op, cx))
                            .children(events.iter().map(|(event, details)| {
                                column()
                                    .gap_1()
                                    .child(panel_title(event.clone()))
                                    .when_some(details.clone(), |view, detail| {
                                        view.child(label(detail))
                                    })
                            })),
                    ),
                )
                .footer(
                    row()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("close-recorded-change")
                                .outline()
                                .label("Close")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .when(can_undo, |row| {
                            row.child(
                                Button::new("rollback-operation")
                                    .danger()
                                    .label("Undo operation…")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = desktop.update(cx, |this, cx| {
                                            this.confirm_rollback(Some(id.clone()), window, cx);
                                        });
                                    }),
                            )
                        }),
                )
        });
    }

    fn confirm_rollback(
        &mut self,
        operation: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = &self.history.selected else {
            return;
        };
        let id = detail.batch.id.clone();
        let message = if operation.is_some() {
            "Undo the selected operation? Tagwise checks for file conflicts before making changes."
        } else {
            "Undo the remaining applied operations in this batch? Tagwise checks for file conflicts before making changes."
        };
        self.confirm(
            window,
            cx,
            "Undo applied changes?",
            message,
            "Undo changes",
            move |this, cx| {
                *this.progress.lock().unwrap() = "Starting rollback…".into();
                let report = progress_sink(&this.progress);
                let worker = this.app.start_rollback(id, operation, move |done, total| {
                    report(format!("Undoing changes · {done} of {total}"));
                })?;
                this.job = Some(Job::Rollback(worker));
                this.watch(cx);
                Ok(())
            },
        );
    }
}

fn history_event_detail(details: &serde_json::Value) -> Option<String> {
    let text = |value: &serde_json::Value| {
        value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
    };
    text(&details["message"])
        .or_else(|| text(&details["conflict"]["reason"]))
        .or_else(|| text(&details["reason"]))
        .or_else(|| text(details))
        .or_else(|| {
            details
                .as_object()
                .filter(|fields| {
                    fields
                        .keys()
                        .any(|key| !matches!(key.as_str(), "message" | "conflict"))
                })
                .map(|_| details.to_string())
        })
}

fn history_time(time: &str) -> String {
    time.split('.').next().unwrap_or(time).replace('T', " ")
}

fn operation_details(op: &Operation, cx: &gpui_kit::App) -> Div {
    column()
        .gap_2()
        .child(
            div()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(op.target.clone()),
        )
        .child(label(format!(
            "{} · {}",
            operation_name(&op.kind),
            op.producer_id
        )))
        .when_some(op.conflict.as_ref(), |view, conflict| {
            view.child(
                div()
                    .text_color(cx.theme().danger)
                    .child(conflict.reason.clone()),
            )
        })
        .child(match &op.kind {
            OperationKind::UpdateTags { tags } => {
                column()
                    .gap_2()
                    .children(tags.iter().map(|(field, values)| {
                        column()
                            .child(label(field.clone()))
                            .child(if values.is_empty() {
                                "Clear field".into()
                            } else {
                                values.join(" · ")
                            })
                    }))
            }
            OperationKind::RemoveTags { fields } => column().child(fields.join(", ")),
            OperationKind::RenameFile { destination }
            | OperationKind::MoveFile { destination, .. }
            | OperationKind::RenameDirectory { destination }
            | OperationKind::MoveDirectory { destination } => column()
                .child(label("Destination"))
                .child(destination.clone()),
            OperationKind::UpdateArtwork { artwork } => column().child(format!(
                "{} · {} bytes",
                artwork.mime_type,
                artwork.data.len()
            )),
            OperationKind::RemoveArtwork {} => column(),
        })
        .when_some(op.previous_tags.as_ref(), |view, tags| {
            view.child(label("Previous tags"))
                .children(tags.iter().map(|(field, values)| {
                    column()
                        .child(label(field.clone()))
                        .child(values.join(" · "))
                }))
        })
}

fn operation_name(kind: &OperationKind) -> &'static str {
    match kind {
        OperationKind::UpdateTags { .. } => "Update tags",
        OperationKind::RemoveTags { .. } => "Remove tags",
        OperationKind::RenameFile { .. } => "Rename file",
        OperationKind::MoveFile { .. } => "Move file",
        OperationKind::RenameDirectory { .. } => "Rename folder",
        OperationKind::MoveDirectory { .. } => "Move folder",
        OperationKind::UpdateArtwork { .. } => "Update artwork",
        OperationKind::RemoveArtwork {} => "Remove artwork",
    }
}

fn review_status(status: &ReviewStatus) -> &'static str {
    match status {
        ReviewStatus::Pending => "Pending",
        ReviewStatus::Accepted => "Accepted",
        ReviewStatus::Rejected => "Rejected",
    }
}

fn execution_status(status: &tagwise_app::domain::ExecutionStatus) -> &'static str {
    use tagwise_app::domain::ExecutionStatus::*;
    match status {
        Pending => "Pending",
        Applying => "Applying",
        Uncertain => "Uncertain",
        Applied => "Applied",
        Failed => "Failed",
        Conflict => "Conflict",
        Reverted => "Reverted",
    }
}
