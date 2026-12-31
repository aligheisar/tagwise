mod management;

use std::{collections::BTreeMap, sync::Arc, thread::JoinHandle};

use anyhow::{Context as _, Result, anyhow, ensure};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable,
    button::{Button, ButtonVariants, DropdownButton},
    input::{Input, InputState},
    list::ListItem,
    menu::PopupMenuItem,
    spinner::Spinner,
    tab::TabBar,
    toolbar::Toolbar,
};
use gpui_kit::{Context, Div, Entity, SharedString, Window, div, prelude::*};
use tagwise_app::{
    App, Cancel, ProducerCatalog, ProducerStep, Template,
    domain::{ArgumentKind, ArgumentValue, ProducerArgument},
};

use crate::{
    desktop::{Desktop, Job, progress_sink},
    style::*,
};

pub struct Pipeline {
    pub discovery: Option<JoinHandle<Result<ProducerCatalog>>>,
    creating: bool,
    previous_steps: Option<Vec<ProducerStep>>,
    catalog: Arc<ProducerCatalog>,
    ids: Vec<String>,
    steps: Vec<ProducerStep>,
    selected: Option<usize>,
    draft: Option<ArgumentDraft>,
    templates: Vec<Template>,
    show_templates: bool,
    template_name: Entity<InputState>,
}

struct ArgumentDraft {
    index: usize,
    fields: Vec<(ProducerArgument, FieldValue)>,
}

enum FieldValue {
    Text(Entity<InputState>),
    Choice(Option<ArgumentValue>),
}

impl Pipeline {
    pub fn new(
        discovery: Option<JoinHandle<Result<ProducerCatalog>>>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        Self {
            discovery,
            creating: false,
            previous_steps: None,
            catalog: Arc::default(),
            ids: Vec::new(),
            steps: Vec::new(),
            selected: None,
            draft: None,
            templates: Vec::new(),
            show_templates: false,
            template_name: cx.new(|cx| InputState::new(window, cx).placeholder("Template name")),
        }
    }

    pub fn load_catalog(&mut self, catalog: ProducerCatalog, app: &App) -> Result<()> {
        self.ids = app.ordered_producer_ids(&catalog)?;
        self.catalog = Arc::new(catalog);
        self.templates = app.producer_templates()?;
        Ok(())
    }

    fn title(&self, id: &str) -> String {
        self.catalog
            .metadata(id)
            .map_or_else(|| id.into(), |metadata| metadata.title.clone())
    }
}

impl Desktop {
    pub fn producers_page(&self, cx: &mut Context<Self>) -> Div {
        let running = self.busy()
            || self.pipeline.discovery.is_some()
            || self.pipeline.draft.is_some()
            || self.pipeline.creating;
        let can_run = !running && self.library.is_some() && !self.pipeline.steps.is_empty();
        let desktop = cx.weak_entity();
        column()
            .flex_1()
            .gap_3()
            .child(
                Toolbar::new("producer-toolbar")
                    .content(
                        div()
                            .flex_1()
                            .child(label("Steps run in order and create proposals for review.")),
                    )
                    .content(
                        Button::new("new-producer")
                            .outline()
                            .icon(IconName::Plus)
                            .label("New producer")
                            .disabled(running)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_producer_dialog(window, cx)
                            })),
                    )
                    .child(
                        Button::new("refresh-producers")
                            .icon(IconName::RefreshCw)
                            .tooltip("Refresh producers")
                            .accessibility_label("Refresh producers")
                            .disabled(running)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let result = this.app.start_producer_discovery().map(|worker| {
                                    this.pipeline.discovery = Some(worker);
                                    this.watch(cx);
                                });
                                this.changed(result.map_err(Into::into), cx);
                            })),
                    )
                    .content(
                        DropdownButton::new("generate-actions")
                            .primary()
                            .disabled(!can_run)
                            .menu_accessibility_label("Generation options")
                            .button(
                                Button::new("generate")
                                    .icon(IconName::Play)
                                    .label("Generate proposals")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.request_run(this.pipeline.steps.clone(), window, cx);
                                    })),
                            )
                            .dropdown_menu({
                                let has_selection = self.pipeline.selected.is_some();
                                move |menu, _, _| {
                                    let desktop = desktop.clone();
                                    menu.item(
                                        PopupMenuItem::new("Run selected step")
                                            .icon(IconName::Play)
                                            .disabled(!has_selection)
                                            .on_click(move |_, window, cx| {
                                                let _ = desktop.update(cx, |this, cx| {
                                                    if let Some(step) =
                                                        this.pipeline.selected.and_then(|index| {
                                                            this.pipeline.steps.get(index)
                                                        })
                                                    {
                                                        this.request_run(
                                                            vec![step.clone()],
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                });
                                            }),
                                    )
                                }
                            }),
                    ),
            )
            .child(detail_split(
                "producer-split",
                self.pipeline_panel(running, cx),
                if let Some(draft) = &self.pipeline.draft {
                    self.arguments_panel(draft, cx)
                } else {
                    self.catalog_panel(running, cx)
                },
                335.,
            ))
    }

    fn pipeline_panel(&self, disabled: bool, cx: &mut Context<Self>) -> Div {
        card(cx)
            .flex_1()
            .child(
                table_row(cx)
                    .justify_between()
                    .child(panel_title("Pipeline"))
                    .child(label(format!("{} steps", self.pipeline.steps.len()))),
            )
            .child(if self.pipeline.steps.is_empty() {
                empty("No producer steps", "Add a producer or load a template.").into_any_element()
            } else {
                scroll("pipeline-steps")
                    .children(self.pipeline.steps.iter().enumerate().map(|(index, step)| {
                        let selected = self.pipeline.selected == Some(index);
                        let configurable = self
                            .pipeline
                            .catalog
                            .metadata(&step.producer_id)
                            .is_some_and(|metadata| !metadata.arguments.is_empty());
                        let step_name =
                            format!("{}. {}", index + 1, self.pipeline.title(&step.producer_id));
                        ListItem::new(step.instance_id.clone())
                            .accessibility_label(step_name.clone())
                            .tab_index(0)
                            .selected(selected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.pipeline.draft.is_none() {
                                    this.pipeline.selected = Some(index);
                                    cx.notify();
                                }
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(step_name))
                            .when(selected, |row| {
                                row.child(
                                    Button::new("configure-step")
                                        .ghost()
                                        .label("Edit")
                                        .disabled(disabled || !configurable)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.edit_step(index, window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("step-up")
                                        .ghost()
                                        .icon(IconName::ArrowUp)
                                        .tooltip("Move step up")
                                        .accessibility_label("Move step up")
                                        .disabled(disabled || index == 0)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.move_step(index, index - 1, cx)
                                        })),
                                )
                                .child(
                                    Button::new("step-down")
                                        .ghost()
                                        .icon(IconName::ArrowDown)
                                        .tooltip("Move step down")
                                        .accessibility_label("Move step down")
                                        .disabled(
                                            disabled || index + 1 == self.pipeline.steps.len(),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.move_step(index, index + 1, cx)
                                        })),
                                )
                                .child(
                                    Button::new("remove-step")
                                        .ghost()
                                        .icon(IconName::Trash)
                                        .tooltip("Remove step")
                                        .accessibility_label("Remove step")
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pipeline.steps.remove(index);
                                            this.pipeline.selected = None;
                                            cx.notify();
                                        })),
                                )
                            })
                    }))
                    .into_any_element()
            })
    }

    fn catalog_panel(&self, disabled: bool, cx: &mut Context<Self>) -> Div {
        let tabs = TabBar::new("producer-catalog-tabs")
            .underline()
            .child("Catalog")
            .child("Templates")
            .selected_index(usize::from(self.pipeline.show_templates))
            .on_click(cx.listener(|this, index: &usize, _, cx| {
                this.pipeline.show_templates = *index == 1;
                cx.notify();
            }));
        card(cx)
            .flex_1()
            .child(table_row(cx).child(tabs))
            .child(if self.pipeline.show_templates {
                scroll("producer-templates")
                    .p_3()
                    .gap_3()
                    .when(!self.pipeline.templates.is_empty(), |view| {
                        view.child(label("Load a template to replace the current pipeline."))
                    })
                    .children(self.pipeline.templates.iter().enumerate().map(
                        |(index, template)| {
                            let rename = template.name.clone();
                            let remove = template.name.clone();
                            column()
                                .gap_1()
                                .child(
                                    Button::new(("template", index))
                                        .outline()
                                        .label(template.name.clone())
                                        .justify_start()
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let result = this
                                                .app
                                                .instantiate_template(
                                                    &this.pipeline.catalog,
                                                    &this.pipeline.templates[index],
                                                )
                                                .map(|steps| {
                                                    this.pipeline.previous_steps =
                                                        Some(std::mem::replace(
                                                            &mut this.pipeline.steps,
                                                            steps,
                                                        ));
                                                    this.pipeline.selected = None;
                                                });
                                            this.changed(result, cx);
                                        })),
                                )
                                .when(!template.built_in, |view| {
                                    view.child(
                                        row()
                                            .gap_1()
                                            .child(
                                                Button::new(format!("rename-{rename}"))
                                                    .ghost()
                                                    .label("Rename")
                                                    .disabled(disabled)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.rename_template_dialog(
                                                                rename.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(format!("delete-{remove}"))
                                                    .ghost()
                                                    .label("Delete")
                                                    .disabled(disabled)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.delete_template_dialog(
                                                                remove.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        },
                                                    )),
                                            ),
                                    )
                                })
                        },
                    ))
                    .when(self.pipeline.previous_steps.is_some(), |view| {
                        view.child(
                            Button::new("undo-load-template")
                                .ghost()
                                .label("Undo template load")
                                .disabled(disabled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(steps) = this.pipeline.previous_steps.take() {
                                        this.pipeline.steps = steps;
                                        this.pipeline.selected = None;
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .child(
                        row()
                            .gap_2()
                            .child(Input::new(&self.pipeline.template_name).flex_1())
                            .child(
                                Button::new("save-template")
                                    .outline()
                                    .label("Save")
                                    .disabled(disabled || self.pipeline.steps.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let name = this.pipeline.template_name.read(cx).value();
                                        let result = this
                                            .app
                                            .save_producer_template(
                                                &name,
                                                &this.pipeline.catalog,
                                                &this.pipeline.steps,
                                            )
                                            .and_then(|()| this.app.producer_templates())
                                            .map(|templates| {
                                                this.pipeline.templates = templates;
                                                this.notice = "Producer template saved".into();
                                            });
                                        this.changed(result, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            } else {
                scroll("producer-catalog")
                    .p_3()
                    .gap_3()
                    .when(self.pipeline.discovery.is_some(), |view| {
                        view.child(
                            row()
                                .gap_2()
                                .child(Spinner::new())
                                .child(label("Discovering producers…")),
                        )
                    })
                    .children(self.pipeline.ids.iter().filter_map(|id| {
                        let metadata = self.pipeline.catalog.metadata(id)?;
                        let remove_id = id.clone();
                        let id = id.clone();
                        Some(
                            column()
                                .gap_1()
                                .px_3()
                                .py_2()
                                .rounded_lg()
                                .bg(cx.theme().muted)
                                .child(
                                    row()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .child(metadata.title.clone()),
                                        )
                                        .child(
                                            Button::new(SharedString::from(id.clone()))
                                                .outline()
                                                .label("Add")
                                                .disabled(disabled)
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let result = this
                                                            .app
                                                            .new_producer_step(
                                                                &this.pipeline.catalog,
                                                                id.clone(),
                                                            )
                                                            .map(|step| {
                                                                let index =
                                                                    this.pipeline.steps.len();
                                                                this.pipeline.steps.push(step);
                                                                this.pipeline.selected =
                                                                    Some(index);
                                                                this.edit_step(index, window, cx);
                                                            });
                                                        this.changed(result, cx);
                                                    },
                                                )),
                                        ),
                                )
                                .child(label(metadata.description.clone()))
                                .when(self.pipeline.catalog.removable(&remove_id), |view| {
                                    view.child(
                                        Button::new(format!("remove-{remove_id}"))
                                            .ghost()
                                            .label("Remove producer")
                                            .disabled(disabled)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.remove_producer_dialog(
                                                    remove_id.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })),
                                    )
                                }),
                        )
                    }))
                    .children(
                        self.pipeline
                            .catalog
                            .diagnostics()
                            .iter()
                            .map(|diagnostic| {
                                label(format!(
                                    "{} · {}",
                                    diagnostic.path.display(),
                                    diagnostic.message
                                ))
                            }),
                    )
                    .into_any_element()
            })
    }

    fn move_step(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.pipeline.steps.swap(from, to);
        self.pipeline.selected = Some(to);
        cx.notify();
    }

    fn edit_step(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let step = &self.pipeline.steps[index];
        let Some(metadata) = self.pipeline.catalog.metadata(&step.producer_id) else {
            return;
        };
        if metadata.arguments.is_empty() {
            return;
        }
        let fields = metadata
            .arguments
            .iter()
            .map(|field| {
                let value = step.arguments.get(&field.name).or(field.value.as_ref());
                let editor = match &field.kind {
                    ArgumentKind::String { choices: None }
                    | ArgumentKind::Integer { .. }
                    | ArgumentKind::Number => {
                        let text = match value {
                            Some(ArgumentValue::String(value)) => value.clone(),
                            Some(ArgumentValue::Integer(value)) => value.to_string(),
                            Some(ArgumentValue::Number(value)) => value.to_string(),
                            _ => String::new(),
                        };
                        FieldValue::Text(
                            cx.new(|cx| InputState::new(window, cx).default_value(text)),
                        )
                    }
                    _ => FieldValue::Choice(value.cloned()),
                };
                (field.clone(), editor)
            })
            .collect();
        self.pipeline.draft = Some(ArgumentDraft { index, fields });
        cx.notify();
    }

    fn arguments_panel(&self, draft: &ArgumentDraft, cx: &mut Context<Self>) -> Div {
        card(cx)
            .flex_1()
            .child(table_row(cx).child(panel_title("Producer arguments")))
            .child(
                scroll("producer-arguments")
                    .p_3()
                    .gap_4()
                    .when(
                        self.pipeline.steps[draft.index].producer_id
                            == tagwise_app::AI_INSTRUCTIONS_ID,
                        |view| {
                            view.child(row().gap_1().flex_wrap().children(
                                tagwise_app::AI_INSTRUCTION_PRESETS.map(|(name, instruction)| {
                                    Button::new(name)
                                        .outline()
                                        .label(name)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if let Some(draft) = &this.pipeline.draft
                                                && let Some((_, FieldValue::Text(input))) = draft
                                                    .fields
                                                    .iter()
                                                    .find(|(field, _)| field.name == "instruction")
                                            {
                                                input.update(cx, |input, cx| {
                                                    input.set_value(instruction, window, cx)
                                                });
                                            }
                                        }))
                                }),
                            ))
                        },
                    )
                    .children(
                        draft
                            .fields
                            .iter()
                            .enumerate()
                            .map(|(index, (field, value))| {
                                column()
                                    .gap_1()
                                    .child(
                                        div()
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .child(field.name.clone()),
                                    )
                                    .child(label(field.description.clone()))
                                    .child(match value {
                                        FieldValue::Text(input) => {
                                            Input::new(input).into_any_element()
                                        }
                                        FieldValue::Choice(value) => {
                                            let options = match &field.kind {
                                                ArgumentKind::Boolean => vec![
                                                    ("On".into(), ArgumentValue::Boolean(true)),
                                                    ("Off".into(), ArgumentValue::Boolean(false)),
                                                ],
                                                ArgumentKind::String {
                                                    choices: Some(choices),
                                                } => choices
                                                    .iter()
                                                    .map(|choice| {
                                                        (
                                                            choice.clone(),
                                                            ArgumentValue::String(choice.clone()),
                                                        )
                                                    })
                                                    .collect(),
                                                ArgumentKind::MultiSelect { choices } => choices
                                                    .iter()
                                                    .map(|choice| {
                                                        (
                                                            choice.clone(),
                                                            ArgumentValue::MultiSelect(vec![
                                                                choice.clone(),
                                                            ]),
                                                        )
                                                    })
                                                    .collect(),
                                                _ => Vec::new(),
                                            };
                                            row()
                                                .flex_wrap()
                                                .gap_1()
                                                .children(options.into_iter().enumerate().map(
                                                    |(choice, (label, option))| {
                                                        let selected = match (value, &option) {
                                                            (
                                                                Some(ArgumentValue::MultiSelect(
                                                                    values,
                                                                )),
                                                                ArgumentValue::MultiSelect(choice),
                                                            ) => values.contains(&choice[0]),
                                                            _ => value.as_ref() == Some(&option),
                                                        };
                                                        Button::new((
                                                        SharedString::from(field.name.clone()),
                                                        choice,
                                                    ))
                                                    .outline()
                                                    .selected(selected)
                                                    .label(label)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        let Some(draft) = &mut this.pipeline.draft
                                                        else {
                                                            return;
                                                        };
                                                        let FieldValue::Choice(value) =
                                                            &mut draft.fields[index].1
                                                        else {
                                                            return;
                                                        };
                                                        if let ArgumentValue::MultiSelect(choice) =
                                                            &option
                                                        {
                                                            let mut values = match value.take() {
                                                                Some(
                                                                    ArgumentValue::MultiSelect(
                                                                        values,
                                                                    ),
                                                                ) => values,
                                                                _ => Vec::new(),
                                                            };
                                                            if values.contains(&choice[0]) {
                                                                values.retain(|entry| {
                                                                    entry != &choice[0]
                                                                });
                                                            } else {
                                                                values.push(choice[0].clone());
                                                            }
                                                            *value = Some(
                                                                ArgumentValue::MultiSelect(values),
                                                            );
                                                        } else {
                                                            *value = Some(option.clone());
                                                        }
                                                        cx.notify();
                                                    }))
                                                    },
                                                ))
                                                .into_any_element()
                                        }
                                    })
                            }),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .p_3()
                    .child(
                        Button::new("cancel-arguments")
                            .outline()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pipeline.draft = None;
                                this.changed(Ok(()), cx);
                            })),
                    )
                    .child(
                        Button::new("reset-arguments")
                            .ghost()
                            .label("Defaults")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(draft) = &mut this.pipeline.draft {
                                    for (field, editor) in &mut draft.fields {
                                        match editor {
                                            FieldValue::Choice(value) => {
                                                *value = field.value.clone()
                                            }
                                            FieldValue::Text(input) => {
                                                let default = match &field.value {
                                                    Some(ArgumentValue::String(value)) => {
                                                        value.clone()
                                                    }
                                                    Some(ArgumentValue::Integer(value)) => {
                                                        value.to_string()
                                                    }
                                                    Some(ArgumentValue::Number(value)) => {
                                                        value.to_string()
                                                    }
                                                    _ => String::new(),
                                                };
                                                input.update(cx, |input, cx| {
                                                    input.set_value(default, window, cx)
                                                });
                                            }
                                        }
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("save-arguments")
                            .primary()
                            .label("Save arguments")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let result = this.save_arguments(cx);
                                this.changed(result, cx);
                            })),
                    ),
            )
    }

    fn save_arguments(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let Some(draft) = &self.pipeline.draft else {
            return Ok(());
        };
        let mut arguments = BTreeMap::new();
        for (field, input) in &draft.fields {
            let value = match input {
                FieldValue::Choice(value) => value.clone(),
                FieldValue::Text(input) => {
                    let text = input.read(cx).value();
                    match &field.kind {
                        ArgumentKind::String { .. } => {
                            Some(ArgumentValue::String(text.to_string()))
                        }
                        _ if text.trim().is_empty() => None,
                        ArgumentKind::Integer { .. } => {
                            Some(ArgumentValue::Integer(text.trim().parse().with_context(
                                || format!("{} requires a whole number", field.name),
                            )?))
                        }
                        _ => {
                            Some(ArgumentValue::Number(text.trim().parse().with_context(
                                || format!("{} requires a number", field.name),
                            )?))
                        }
                    }
                }
            };
            let mut field = field.clone();
            field.value = value;
            field
                .validate()
                .map_err(|error| anyhow!("{} · {error}", field.name))?;
            if let Some(value) = field.value {
                arguments.insert(field.name, value);
            }
        }
        self.pipeline.steps[draft.index].arguments = arguments;
        self.pipeline.draft = None;
        Ok(())
    }

    fn request_run(
        &mut self,
        steps: Vec<ProducerStep>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            let library = self
                .library
                .as_ref()
                .ok_or_else(|| anyhow!("Open a music folder first"))?;
            for step in &steps {
                let metadata = self
                    .pipeline
                    .catalog
                    .metadata(&step.producer_id)
                    .ok_or_else(|| anyhow!("Producer {} is unavailable", step.producer_id))?;
                if let Some(field) = self.pipeline.catalog.missing_required_argument(step) {
                    return Err(anyhow!("{} requires {field}", metadata.title));
                }
            }
            if let Some(estimate) = self.app.estimate_run(&library.id, &steps)? {
                let detail = format!(
                    "{} tracks in {} folders. {} ({}) can receive prompts and indexed metadata. Estimated requests: {}. Maximum: {}.",
                    estimate.tracks,
                    estimate.folders,
                    estimate.provider,
                    estimate.model,
                    estimate.estimated_requests,
                    estimate.max_requests
                );
                let id = library.id.clone();
                self.confirm(
                    window,
                    cx,
                    "Run AI Instructions?",
                    &detail,
                    "Generate proposals",
                    move |this, cx| {
                        ensure!(
                            this.library
                                .as_ref()
                                .is_some_and(|library| library.id == id),
                            "The selected library changed"
                        );
                        this.start_generation(steps, cx)
                    },
                );
                Ok(())
            } else {
                self.start_generation(steps, cx)
            }
        })();
        self.changed(result, cx);
    }

    fn start_generation(&mut self, steps: Vec<ProducerStep>, cx: &mut Context<Self>) -> Result<()> {
        let library = self
            .library
            .as_ref()
            .ok_or_else(|| anyhow!("Open a music folder first"))?;
        let cancel = Cancel::default();
        *self.progress.lock().unwrap() = "Generating proposals…".into();
        let worker = self.app.start_batch_generation(
            library.id.clone(),
            Arc::clone(&self.pipeline.catalog),
            steps,
            self.app.initial_review()?,
            cancel.clone(),
            progress_sink(&self.progress),
        )?;
        self.job = Some(Job::Generate(worker, cancel));
        self.watch(cx);
        Ok(())
    }
}
