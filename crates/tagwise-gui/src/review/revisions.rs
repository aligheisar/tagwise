use anyhow::{Result, ensure};
use gpui_kit::component::{
    Disableable, Selectable, WindowExt,
    button::{Button, ButtonVariants},
};
use gpui_kit::{Context, Render, WeakEntity, Window, prelude::*, px};
use tagwise_app::{Revision, Turn, Version, domain::OperationBatch};

use crate::{desktop::Desktop, style::*};

struct Timeline {
    desktop: WeakEntity<Desktop>,
    batch: String,
    version: Version,
    revisions: Vec<Revision>,
    selected: i64,
    page: usize,
    preview: OperationBatch,
    conversation: Vec<Turn>,
    read_only: bool,
    error: Option<String>,
}

impl Desktop {
    pub(super) fn open_revisions(
        &mut self,
        archived: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            let review = if archived {
                let Some(detail) = &self.history.selected else {
                    return Ok(());
                };
                self.app.archived_review(&detail.batch.id)?
            } else {
                let Some(review) = &self.review.current else {
                    return Ok(());
                };
                self.app
                    .review_batch(&review.batch.library_id, &review.batch.id)?
            };
            let batch = review.batch.id.clone();
            let version = review.version;
            let revisions = self.app.review_revisions(&batch)?;
            let conversation = self.app.conversation(&batch, version.turn, 30)?;
            let desktop = cx.weak_entity();
            let timeline = cx.new(|_| Timeline {
                desktop,
                batch,
                version,
                revisions,
                selected: version.revision,
                page: 0,
                preview: review.batch,
                conversation,
                read_only: archived,
                error: None,
            });
            window.open_dialog(cx, move |dialog, _, _| {
                dialog
                    .title("Review revisions")
                    .width(px(780.))
                    .child(timeline.clone())
            });
            Ok(())
        })();
        self.changed(result, cx);
    }
}

impl Timeline {
    fn select(&mut self, revision: i64, cx: &mut Context<Self>) {
        let turn = self
            .revisions
            .iter()
            .find(|entry| entry.id == revision)
            .and_then(|entry| entry.turn);
        let result = self
            .desktop
            .read_with(cx, |desktop, _| -> Result<_> {
                Ok((
                    desktop.app.review_at(&self.batch, revision)?,
                    desktop.app.conversation(&self.batch, turn, 30)?,
                ))
            })
            .and_then(|result| result);
        self.error = match result {
            Ok((preview, conversation)) => {
                self.selected = revision;
                self.page = 0;
                self.preview = preview;
                self.conversation = conversation;
                None
            }
            Err(error) => Some(format!("{error:#}")),
        };
        cx.notify();
    }

    fn resume(&mut self, keep_chat: bool, window: &mut Window, cx: &mut Context<Self>) {
        let result = self
            .desktop
            .update(cx, |desktop, cx| -> Result<()> {
                ensure!(!desktop.busy(), "Wait for the current task to finish");
                desktop
                    .app
                    .activate_review(&self.batch, self.version, self.selected, keep_chat)?;
                desktop.refresh_reviews(Some(&self.batch), cx)?;
                cx.notify();
                Ok(())
            })
            .and_then(|result| result);
        match result {
            Ok(()) => window.close_dialog(cx),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        column()
            .gap_3()
            .child(
                row()
                    .items_stretch()
                    .gap_4()
                    .h(px(350.))
                    .child(
                        scroll("timeline-revisions")
                            .w(px(235.))
                            .flex_none()
                            .gap_1()
                            .children(self.revisions.iter().map(|revision| {
                                let id = revision.id;
                                let name = if id == self.version.revision {
                                    format!("#{} · {} (Current)", id, revision.description)
                                } else {
                                    format!("#{} · {}", id, revision.description)
                                };
                                Button::new(("revision", id as u64))
                                    .ghost()
                                    .label(name)
                                    .selected(self.selected == id)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.select(id, cx)),
                                    )
                            })),
                    )
                    .child(
                        scroll("revision-preview")
                            .gap_3()
                            .child(panel_title(format!(
                                "Revision #{} · {} proposals",
                                self.selected,
                                self.preview.operations.len()
                            )))
                            .when(self.preview.operations.len() > 50, |view| {
                                view.child(
                                    row()
                                        .gap_2()
                                        .child(
                                            Button::new("previous-revision-page")
                                                .ghost()
                                                .label("Previous 50")
                                                .disabled(self.page == 0)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.page = this.page.saturating_sub(1);
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("next-revision-page")
                                                .ghost()
                                                .label("Next 50")
                                                .disabled(
                                                    (self.page + 1) * 50
                                                        >= self.preview.operations.len(),
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.page += 1;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            })
                            .children(
                                self.preview
                                    .operations
                                    .iter()
                                    .skip(self.page * 50)
                                    .take(50)
                                    .map(|op| {
                                        column()
                                            .gap_1()
                                            .child(panel_title(format!(
                                                "{} · {:?}",
                                                op.target, op.review
                                            )))
                                            .child(super::operation_details(op, cx))
                                    }),
                            )
                            .children(self.conversation.iter().map(|turn| {
                                column()
                                    .gap_1()
                                    .child(panel_title(turn.instruction.clone()))
                                    .child(label(turn.reply.clone()))
                            })),
                    ),
            )
            .when_some(self.error.clone(), |view, error| view.child(label(error)))
            .when(!self.read_only, |view| {
                view.child(
                    row()
                        .gap_2()
                        .child(
                            Button::new("continue-revision")
                                .outline()
                                .label("Continue from revision")
                                .disabled(self.version.revision == self.selected)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.resume(false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("resume-revision")
                                .primary()
                                .label("Resume with conversation")
                                .disabled(self.version.revision == self.selected)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.resume(true, window, cx)
                                    }),
                                ),
                        ),
                )
            })
    }
}
