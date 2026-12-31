use std::{path::PathBuf, time::Duration};

use anyhow::{Result, ensure};
use gpui_kit::component::{
    WindowExt,
    button::{Button, ButtonVariants},
    form::{Field, Form},
    input::{Input, InputState},
};
use gpui_kit::{Context, Window, prelude::*, px};
use tagwise_app::ProducerMetadata;

use crate::{desktop::Desktop, style::*};

impl Desktop {
    pub(super) fn create_producer_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fields = [
            "Name",
            "ID",
            "Title",
            "Description",
            "Version",
            "Tags",
            "Local SDK override",
        ]
        .map(|name| (name, cx.new(|cx| InputState::new(window, cx))));
        let desktop = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let fields = fields.clone();
            let desktop = desktop.clone();
            dialog.title("Create producer").width(px(540.)).child(
                fields
                    .iter()
                    .fold(
                        Form::new().label_layout(gpui_kit::Axis::Horizontal),
                        |form, (name, input)| {
                            form.child(
                                Field::new()
                                    .label(*name)
                                    .child(Input::new(input).aria_label(*name)),
                            )
                        },
                    )
                    .footer(
                        Button::new("create-producer-project")
                            .primary()
                            .label("Create project")
                            .on_click(move |_, window, cx| {
                                let values =
                                    fields.each_ref().map(|(_, input)| input.read(cx).value());
                                let [name, id, title, description, version, tags, sdk] =
                                    values.each_ref().map(|value| value.trim());
                                let worker = desktop
                                    .update(cx, |this, _| -> Result<_> {
                                        ensure!(!name.is_empty(), "Enter a producer name");
                                        let id = if id.is_empty() { name } else { id };
                                        ensure!(
                                            this.pipeline.catalog.metadata(id).is_none(),
                                            "That producer ID already exists"
                                        );
                                        let metadata = ProducerMetadata {
                                            id: id.into(),
                                            name: name.into(),
                                            title: if title.is_empty() { name } else { title }
                                                .into(),
                                            description: description.into(),
                                            version: if version.is_empty() {
                                                "0.1.0"
                                            } else {
                                                version
                                            }
                                            .into(),
                                            tags: tags
                                                .split(',')
                                                .map(str::trim)
                                                .filter(|tag| !tag.is_empty())
                                                .map(str::to_owned)
                                                .collect(),
                                            arguments: Vec::new(),
                                        };
                                        Ok(this.app.start_create_producer(
                                            metadata,
                                            (!sdk.is_empty()).then(|| PathBuf::from(sdk)),
                                        )?)
                                    })
                                    .and_then(|result| result);
                                match worker {
                                    Ok(worker) => {
                                        let _ = desktop.update(cx, |this, cx| {
                                            this.pipeline.creating = true;
                                            this.notice = "Creating producer project…".into();
                                            cx.spawn(async move |entity, cx| {
                                                while !worker.is_finished() {
                                                    cx.background_executor()
                                                        .timer(Duration::from_millis(75))
                                                        .await;
                                                }
                                                let result = worker
                                                    .join()
                                                    .map_err(|_| {
                                                        anyhow::anyhow!(
                                                            "Producer creation stopped unexpectedly"
                                                        )
                                                    })
                                                    .and_then(|result| result);
                                                let _ = entity.update(cx, |this, cx| {
                                                    this.pipeline.creating = false;
                                                    let result = result.and_then(|()| {
                                                        this.notice =
                                                            "Producer project created".into();
                                                        this.rediscover_producers(cx)
                                                    });
                                                    this.changed(result, cx);
                                                });
                                            })
                                            .detach();
                                            cx.notify();
                                        });
                                        window.close_dialog(cx);
                                    }
                                    Err(error) => {
                                        let message = format!("{error:#}");
                                        window.open_alert_dialog(cx, move |alert, _, _| {
                                            alert
                                                .title("Could not create producer")
                                                .description(message.clone())
                                        });
                                    }
                                }
                            }),
                    ),
            )
        });
    }

    pub(super) fn rediscover_producers(&mut self, cx: &mut Context<Self>) -> Result<()> {
        self.pipeline.discovery = Some(self.app.start_producer_discovery()?);
        self.watch(cx);
        Ok(())
    }

    pub(super) fn remove_producer_dialog(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Remove {}?", self.pipeline.title(&id));
        self.confirm(
            window,
            cx,
            &title,
            "The producer project will be removed from Tagwise.",
            "Remove producer",
            move |this, cx| {
                this.app.uninstall_producer(&this.pipeline.catalog, &id)?;
                this.pipeline.steps.retain(|step| step.producer_id != id);
                this.pipeline.selected = None;
                this.rediscover_producers(cx)
            },
        );
    }

    pub(super) fn rename_template_dialog(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
        let desktop = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let name = name.clone();
            let desktop = desktop.clone();
            dialog.title("Rename template").child(
                column()
                    .gap_3()
                    .child(Input::new(&input).aria_label("Template name"))
                    .child(
                        Button::new("rename-template-save")
                            .primary()
                            .label("Rename")
                            .on_click(move |_, window, cx| {
                                let value = input.read(cx).value();
                                let result = desktop.update(cx, |this, cx| {
                                    let result = this
                                        .app
                                        .rename_producer_template(&name, value.trim())
                                        .and_then(|()| this.app.producer_templates())
                                        .map(|templates| this.pipeline.templates = templates);
                                    let saved = result.is_ok();
                                    this.changed(result, cx);
                                    saved
                                });
                                if matches!(result, Ok(true)) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
        });
    }

    pub(super) fn delete_template_dialog(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Delete “{name}”?");
        self.confirm(
            window,
            cx,
            &title,
            "This removes the saved producer template.",
            "Delete template",
            move |this, _| {
                this.app.delete_producer_template(&name)?;
                this.pipeline.templates = this.app.producer_templates()?;
                Ok(())
            },
        );
    }
}
