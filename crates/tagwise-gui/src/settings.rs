use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable, WindowExt,
    button::{Button, ButtonVariants},
    command::{Command, CommandItem, CommandState},
    input::{Input, InputState},
    radio::RadioGroup,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings, SettingsState},
    toolbar::Toolbar,
};
use gpui_kit::{Context, Div, Entity, SharedString, Window, div, prelude::*, px};
use tagwise_app::{
    AiConfig, Cancel, InitialReview, Model, ModelDiscovery, ProviderKind, set_ai_endpoint,
};

use crate::{
    appearance::{Appearance, PREFERENCES_KEY, Palette, ThemePreferences},
    desktop::Desktop,
    style::*,
};

enum Field {
    Endpoint,
    Key,
    Model,
    Context,
    Generation,
    Timeout,
    Calls,
}

pub(crate) struct SettingsView {
    config: AiConfig,
    saved_enabled: bool,
    initial_review: InitialReview,
    pub(crate) theme: ThemePreferences,
    inputs: [Entity<InputState>; 7],
    component_state: Entity<SettingsState>,
    models: Vec<Model>,
    checking: Option<Cancel>,
}

impl SettingsView {
    pub(crate) fn new(
        config: AiConfig,
        initial_review: InitialReview,
        theme: ThemePreferences,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let values = [
            config.endpoint.clone(),
            config.api_key.clone(),
            config.model.clone(),
            config.context_tokens.to_string(),
            config.generation_tokens.to_string(),
            config.timeout_seconds.to_string(),
            config.max_calls.to_string(),
        ];
        let mut values = values.into_iter();
        let inputs = std::array::from_fn(|index| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(values.next().expect("one default per AI field"))
                    .masked(index == Field::Key as usize)
            })
        });
        Self {
            saved_enabled: config.enabled,
            config,
            initial_review,
            theme,
            inputs,
            component_state: cx.new(|cx| SettingsState::new(window, cx)),
            models: Vec::new(),
            checking: None,
        }
    }

    fn read_config(&self, require_model: bool, cx: &gpui_kit::App) -> Result<AiConfig> {
        let value = |field: Field| {
            self.inputs[field as usize]
                .read(cx)
                .value()
                .trim()
                .to_owned()
        };
        let mut config = self.config.clone();
        let endpoint = value(Field::Endpoint);
        set_ai_endpoint(&mut config, &endpoint);
        let key = value(Field::Key);
        if config.endpoint == self.config.endpoint || key != self.config.api_key {
            config.api_key = key;
        }
        config.model = value(Field::Model);
        config.context_tokens = value(Field::Context)
            .parse()
            .context("Enter a valid context token limit")?;
        config.generation_tokens = value(Field::Generation)
            .parse()
            .context("Enter a valid generation token limit")?;
        config.timeout_seconds = value(Field::Timeout)
            .parse()
            .context("Enter a valid timeout in seconds")?;
        config.max_calls = value(Field::Calls)
            .parse()
            .context("Enter a valid maximum call count")?;
        config.validate()?;
        if config.enabled && require_model {
            ensure!(!config.model.is_empty(), "Choose or enter a model");
            config.build_provider()?;
        }
        Ok(config)
    }

    fn provider(&mut self, provider: ProviderKind, window: &mut Window, cx: &mut Context<Desktop>) {
        if self.config.provider != provider {
            self.config.set_provider(provider);
            self.models.clear();
            for (field, value) in [
                (Field::Endpoint, self.config.endpoint.clone()),
                (Field::Key, String::new()),
                (Field::Model, String::new()),
            ] {
                self.inputs[field as usize]
                    .update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
    }

    fn field(&self, name: &'static str, field: Field) -> SettingItem {
        let input = self.inputs[field as usize].clone();
        SettingItem::new(
            name,
            SettingField::render(move |_, _, _| Input::new(&input).aria_label(name).w_full()),
        )
        .layout(gpui_kit::Axis::Vertical)
    }
}

impl Desktop {
    pub(crate) fn ai_enabled(&self) -> bool {
        self.settings.saved_enabled
    }

    pub(crate) fn settings_page(&self, cx: &mut Context<Self>) -> Div {
        let settings = &self.settings;
        let checking = settings.checking.is_some();
        let desktop = cx.weak_entity();
        let initial = settings.initial_review;
        let states = [
            InitialReview::Pending,
            InitialReview::Rejected,
            InitialReview::Accepted,
        ];
        let theme = settings.theme;
        let appearance = SettingItem::new(
            "Appearance",
            SettingField::render({
                let desktop = desktop.clone();
                move |_, _, _| {
                    let desktop = desktop.clone();
                    RadioGroup::horizontal("desktop-appearance")
                        .children(Appearance::CHOICES.map(Appearance::label))
                        .selected_index(
                            Appearance::CHOICES
                                .iter()
                                .position(|choice| *choice == theme.appearance),
                        )
                        .on_change(move |index, window, cx| {
                            let _ = desktop.update(cx, |this, cx| {
                                let theme = ThemePreferences {
                                    appearance: Appearance::CHOICES[*index],
                                    ..this.settings.theme
                                };
                                this.save_theme(theme, window, cx);
                            });
                        })
                }
            }),
        )
        .description("Follow your system or keep a fixed light or dark appearance.");
        let palette = SettingItem::new(
            "Color theme",
            SettingField::render({
                let desktop = desktop.clone();
                move |_, _, _| {
                    let desktop = desktop.clone();
                    RadioGroup::horizontal("desktop-palette")
                        .children(Palette::CHOICES.map(Palette::label))
                        .selected_index(
                            Palette::CHOICES
                                .iter()
                                .position(|choice| *choice == theme.palette),
                        )
                        .on_change(move |index, window, cx| {
                            let _ = desktop.update(cx, |this, cx| {
                                let theme = ThemePreferences {
                                    palette: Palette::CHOICES[*index],
                                    ..this.settings.theme
                                };
                                this.save_theme(theme, window, cx);
                            });
                        })
                }
            }),
        );
        let defaults = SettingItem::new(
            "New proposals",
            SettingField::render({
                let desktop = desktop.clone();
                move |_, _, _| {
                    let desktop = desktop.clone();
                    RadioGroup::horizontal("initial-review")
                        .children(["Pending", "Rejected", "Accepted"])
                        .selected_index(states.iter().position(|state| *state == initial))
                        .on_change(move |index, _, cx| {
                            let _ = desktop.update(cx, |this, cx| {
                                let value = states[*index];
                                let result = this
                                    .app
                                    .save_initial_review(value)
                                    .map(|()| this.settings.initial_review = value);
                                this.changed(result, cx);
                            });
                        })
                }
            }),
        );
        let enabled = settings.config.enabled;
        let enable_ai = SettingItem::new(
            "Enable AI",
            SettingField::switch(move |_| enabled, {
                let desktop = desktop.clone();
                move |enabled, cx| {
                    let _ = desktop.update(cx, |this, cx| {
                        this.settings.config.enabled = enabled;
                        cx.notify();
                    });
                }
            }),
        );
        let provider = settings.config.provider;
        let select_provider = SettingItem::new(
            "Provider",
            SettingField::render({
                let desktop = desktop.clone();
                move |_, _, _| {
                    let desktop = desktop.clone();
                    RadioGroup::horizontal("ai-provider")
                        .children(["Ollama", "OpenAI-compatible"])
                        .selected_index(Some(usize::from(provider == ProviderKind::OpenAi)))
                        .disabled(checking)
                        .on_change(move |index, window, cx| {
                            let _ = desktop.update(cx, |this, cx| {
                                let provider = [ProviderKind::Ollama, ProviderKind::OpenAi][*index];
                                this.settings.provider(provider, window, cx);
                                cx.notify();
                            });
                        })
                }
            }),
        );
        let mut connection = SettingGroup::new()
            .title("Connection")
            .item(enable_ai)
            .item(select_provider)
            .item(settings.field("Endpoint", Field::Endpoint));
        if provider == ProviderKind::OpenAi {
            connection = connection.item(settings.field("API key", Field::Key)
                .description("The configured service receives the prompts and library context used for AI requests."));
        }
        let input = settings.inputs[Field::Model as usize].clone();
        let show_models = !settings.models.is_empty();
        connection = connection.item(
            SettingItem::new(
                "Model",
                SettingField::render({
                    let desktop = desktop.clone();
                    move |_, _, _| {
                        let desktop = desktop.clone();
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(Input::new(&input).aria_label("Model").w_full()),
                            )
                            .when(show_models, |row| {
                                row.child(
                                    Button::new("browse-models")
                                        .outline()
                                        .flex_shrink_0()
                                        .label("Browse models…")
                                        .on_click(move |_, window, cx| {
                                            let _ = desktop.update(cx, |this, cx| {
                                                this.browse_models(window, cx);
                                            });
                                        }),
                                )
                            })
                    }
                }),
            )
            .layout(gpui_kit::Axis::Vertical)
            .keywords(["Available models"]),
        );
        let commands = SettingItem::render({
            let desktop = desktop.clone();
            let save_disabled = checking || self.busy() || self.pipeline.discovery.is_some();
            move |_, _, _| {
                let (test, save) = (desktop.clone(), desktop.clone());
                Toolbar::new("ai-setting-actions")
                    .content(
                        Button::new("test-ai")
                            .outline()
                            .icon(if checking {
                                IconName::Close
                            } else {
                                IconName::Network
                            })
                            .label(if checking {
                                "Cancel test"
                            } else {
                                "Test connection"
                            })
                            .on_click(move |_, _, cx| {
                                let _ = test.update(cx, |this, cx| {
                                    let result = this.test_provider(cx);
                                    this.changed(result, cx);
                                });
                            }),
                    )
                    .content(
                        Button::new("save-ai")
                            .primary()
                            .icon(IconName::Check)
                            .label("Save AI settings")
                            .disabled(save_disabled)
                            .on_click(move |_, window, cx| {
                                let _ = save.update(cx, |this, cx| {
                                    let result = this.save_ai_settings(window, cx);
                                    this.changed(result, cx);
                                });
                            }),
                    )
            }
        })
        .keywords(["Test connection", "Save AI settings"]);
        column().size_full().child(
            Settings::new("desktop-settings")
                .state(&settings.component_state)
                .sidebar_width(gpui_kit::px(185.))
                .page(
                    SettingPage::new("General")
                        .group(
                            SettingGroup::new()
                                .title("Theme")
                                .items([appearance, palette]),
                        )
                        .group(SettingGroup::new().title("Review defaults").item(defaults)),
                )
                .page(
                    SettingPage::new("AI provider")
                        .group(connection.item(commands))
                        .group(SettingGroup::new().title("Limits").items([
                            settings.field("Context tokens", Field::Context),
                            settings.field("Generation tokens", Field::Generation),
                            settings.field("Timeout (seconds)", Field::Timeout),
                            settings.field("Maximum calls", Field::Calls),
                        ])),
                ),
        )
    }

    fn save_theme(&mut self, theme: ThemePreferences, window: &Window, cx: &mut Context<Self>) {
        let result = self
            .app
            .save_presentation_preferences(PREFERENCES_KEY, &theme);
        if result.is_ok() {
            self.settings.theme = theme;
            theme.apply(window, cx);
        }
        self.changed(result, cx);
    }

    fn browse_models(&self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.settings.inputs[Field::Model as usize].clone();
        let current = input.read(cx).value();
        let mut names: Vec<_> = self
            .settings
            .models
            .iter()
            .map(|model| SharedString::from(model.name.clone()))
            .collect();
        names.sort();
        names.dedup();
        let names = std::rc::Rc::new(names);
        let state = cx.new(|cx| CommandState::new(window, cx));
        let picker = state.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let names = names.clone();
            dialog.title("Choose a model").width(px(560.)).child(
                Command::new(&state)
                    .bordered(false)
                    .placeholder("Search models…")
                    .aria_label("Available models")
                    .max_h(px(320.))
                    .items(names.iter().map(|name| {
                        CommandItem::new()
                            .label(name.clone())
                            .checked(name == &current)
                    }))
                    .on_confirm(move |index, window, cx| {
                        if let Some(name) = names.get(index.row) {
                            input.update(cx, |input, cx| input.set_value(name.clone(), window, cx));
                            window.close_dialog(cx);
                        }
                    }),
            )
        });
        window.defer(cx, move |window, cx| {
            picker.update(cx, |picker, cx| picker.focus(window, cx))
        });
    }

    fn save_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let config = self.settings.read_config(true, cx)?;
        self.app.save_ai_config(&config)?;
        self.settings.inputs[Field::Key as usize].update(cx, |input, cx| {
            input.set_value(config.api_key.clone(), window, cx)
        });
        self.settings.saved_enabled = config.enabled;
        self.settings.config = config;
        self.pipeline.discovery = Some(self.app.start_producer_discovery()?);
        self.notice = "AI settings saved".into();
        self.watch(cx);
        Ok(())
    }

    fn test_provider(&mut self, cx: &mut Context<Self>) -> Result<()> {
        if let Some(cancel) = &self.settings.checking {
            cancel.cancel();
            return Ok(());
        }
        let check = ModelDiscovery::start(&self.settings.read_config(false, cx)?)?;
        self.settings.checking = Some(check.cancel);
        self.settings.models.clear();
        self.notice = "Testing AI connection…".into();
        cx.spawn(async move |entity, cx| {
            while !check.worker.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(75))
                    .await;
            }
            let result = check
                .worker
                .join()
                .map_err(|_| anyhow::anyhow!("Connection test stopped unexpectedly"))
                .and_then(|result| result);
            let _ = entity.update(cx, |this, cx| {
                this.settings.checking = None;
                let result = result.map(|(provider, models)| {
                    this.notice = format!("{provider} · {} models", models.len());
                    this.settings.models = models;
                });
                this.changed(result, cx);
            });
        })
        .detach();
        Ok(())
    }
}
