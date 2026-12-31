use std::path::PathBuf;

use gpui_kit::assets::IconName;

use anyhow::Result;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon,
    button::{Button, ButtonVariants},
    description_list::{DescriptionItem, DescriptionList},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    toolbar::Toolbar,
};
use gpui_kit::{Context, Div, Entity, PathPromptOptions, Window, div, prelude::*, px};
use tagwise_app::{LibraryIndex, ScanMode, resolve_folder_input};

use crate::{
    desktop::{Desktop, Page},
    path_tree::{PathTree, view_tabs},
    style::*,
};

pub struct LibraryView {
    index: Option<LibraryIndex>,
    selected_file: Option<String>,
    search: Entity<InputState>,
    query: String,
    table_view: bool,
    tree: PathTree,
    matches: Vec<usize>,
    folder: Entity<InputState>,
    show_folder: bool,
    picker_open: bool,
}

impl LibraryView {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search tracks, artists, albums…"));
        cx.subscribe_in(&search, window, |desktop, search, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                desktop.library_view.query = search.read(cx).value().trim().to_lowercase();
                desktop.library_view.filter(cx);
                desktop.update_track_grid(cx);
                cx.notify();
            }
        })
        .detach();
        let folder = cx.new(|cx| InputState::new(window, cx).placeholder("Enter a folder path"));
        cx.subscribe_in(&folder, window, |desktop, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                desktop.open_typed_folder(cx);
            }
        })
        .detach();
        Self {
            index: None,
            selected_file: None,
            search,
            query: String::new(),
            table_view: false,
            tree: PathTree::new(cx, Desktop::select_tree_track),
            matches: Vec::new(),
            folder,
            show_folder: false,
            picker_open: false,
        }
    }

    pub fn set_index(&mut self, index: LibraryIndex, cx: &mut Context<Desktop>) {
        self.index = Some(index);
        self.filter(cx);
    }

    pub fn clear_selection(&mut self) {
        self.index = None;
        self.matches.clear();
        self.selected_file = None;
    }

    fn filter(&mut self, cx: &mut Context<Desktop>) {
        self.matches.clear();
        let Some(index) = &self.index else { return };
        self.matches
            .extend(index.files.iter().enumerate().filter_map(|(i, (file, _))| {
                (self.query.is_empty()
                    || file.path.to_lowercase().contains(&self.query)
                    || ["title", "artist", "album"].iter().any(|field| {
                        file.metadata.tags.get(*field).is_some_and(|values| {
                            values
                                .iter()
                                .any(|value| value.to_lowercase().contains(&self.query))
                        })
                    }))
                .then_some(i)
            }));
        let selected = self.selected_file.as_ref().and_then(|id| {
            self.matches.iter().find_map(|&position| {
                let file = &index.files[position].0;
                (file.id == *id).then_some(file.path.as_str())
            })
        });
        if selected.is_none() {
            self.selected_file = None;
        }
        self.tree.replace(
            "Entire library",
            self.matches
                .iter()
                .map(|&position| (index.files[position].0.path.as_str(), false, None)),
            selected.map(|path| format!("file:{path}").into()),
            !self.query.is_empty(),
            cx,
        );
    }
}

impl Desktop {
    fn select_tree_track(&mut self, item: &str, cx: &mut Context<Self>) {
        if self.library_view.table_view {
            return;
        }
        let source = item.strip_prefix("file:").and_then(|path| {
            let index = self.library_view.index.as_ref()?;
            self.library_view
                .matches
                .iter()
                .position(|&position| index.files[position].0.path == path)
        });
        let previous = self.library_view.selected_file.clone();
        self.select_track(source);
        if self.library_view.selected_file != previous {
            if let Some(source) = source {
                self.tracks.reveal(source, cx);
            } else {
                self.tracks.clear_selection(cx);
            }
            cx.notify();
        }
    }

    fn set_library_view(&mut self, table_view: bool, cx: &mut Context<Self>) {
        self.library_view.table_view = table_view;
        if !table_view
            && let Some(id) = &self.library_view.selected_file
            && let Some(index) = &self.library_view.index
            && let Some((file, _)) = index.files.iter().find(|(file, _)| &file.id == id)
        {
            self.library_view
                .tree
                .reveal(format!("file:{}", file.path).into(), cx);
        }
        cx.notify();
    }

    pub fn select_track(&mut self, row: Option<usize>) {
        self.library_view.selected_file = row
            .and_then(|row| self.library_view.matches.get(row))
            .and_then(|&index| self.library_view.index.as_ref()?.files.get(index))
            .map(|(file, _)| file.id.clone());
    }

    pub fn update_track_grid(&self, cx: &mut Context<Self>) {
        let state = &self.library_view;
        let mut selected = None;
        let rows = state
            .index
            .as_ref()
            .map(|index| {
                state
                    .matches
                    .iter()
                    .enumerate()
                    .map(|(row, &position)| {
                        let (file, _) = &index.files[position];
                        if state.selected_file.as_ref() == Some(&file.id) {
                            selected = Some(row);
                        }
                        let artist = file
                            .metadata
                            .tags
                            .get("artist")
                            .map(|artists| artists.join(" · "));
                        [
                            file.path.clone().into(),
                            artist.unwrap_or_default().into(),
                            if file.missing {
                                "Missing".into()
                            } else {
                                "Indexed".into()
                            },
                        ]
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.tracks.replace(rows, selected, cx);
    }

    pub(crate) fn library_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let libraries = self.libraries.clone();
        let selected = self.library.as_ref();
        let selected_id = selected.map(|library| library.id.clone());
        let desktop = cx.weak_entity();
        let label = selected.map_or("Music folders", |library| library.name.as_str());
        let tooltip = selected.map_or("Choose a music folder", |library| library.root.as_str());
        Button::new("library-switcher")
            .outline()
            .icon(IconName::FolderOpen)
            .label(label.to_owned())
            .tooltip(tooltip.to_owned())
            .max_w(px(190.))
            .disabled(self.busy() || self.library_view.picker_open)
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                let menu = libraries.iter().fold(menu, |menu, library| {
                    let id = library.id.clone();
                    let desktop = desktop.clone();
                    menu.item(
                        PopupMenuItem::new(library.name.clone())
                            .checked(selected_id.as_ref() == Some(&id))
                            .on_click(move |_, _, cx| {
                                let _ = desktop.update(cx, |this, cx| {
                                    if !this.busy() {
                                        let result = this.select_folder(&id, cx);
                                        this.changed(result, cx);
                                    }
                                });
                            }),
                    )
                });
                let menu = if libraries.is_empty() {
                    menu
                } else {
                    menu.separator()
                };
                let add = desktop.clone();
                let remove = desktop.clone();
                let menu = menu.item(
                    PopupMenuItem::new("Add folder")
                        .icon(IconName::Plus)
                        .on_click(move |_, _, cx| {
                            let _ = add.update(cx, |this, cx| {
                                if !this.busy() && !this.library_view.picker_open {
                                    this.pick_folder(cx);
                                }
                            });
                        }),
                );
                if selected_id.is_some() {
                    menu.separator()
                        .item(PopupMenuItem::new("Remove folder…").danger().on_click(
                            move |_, window, cx| {
                                let _ = remove.update(cx, |this, cx| {
                                    if !this.busy() {
                                        this.confirm_remove_folder(window, cx);
                                    }
                                });
                            },
                        ))
                } else {
                    menu
                }
            })
    }

    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        self.library_view.show_folder = true;
        self.page = Page::Library;
        self.library_view.picker_open = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a music folder".into()),
        });
        cx.spawn(async move |entity, cx| {
            let paths = receiver.await;
            entity.update(cx, |this, cx| {
                this.library_view.picker_open = false;
                let result = (|| {
                    if let Some(path) = paths??.and_then(|paths| paths.into_iter().next()) {
                        this.open_folder(path, cx)?;
                    }
                    Ok(())
                })();
                this.changed(result, cx);
            })?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    }

    fn open_typed_folder(&mut self, cx: &mut Context<Self>) {
        let value = self.library_view.folder.read(cx).value();
        if !self.busy() && !self.library_view.picker_open && !value.trim().is_empty() {
            let result = self.open_folder(resolve_folder_input(value.trim(), || None), cx);
            self.changed(result, cx);
        }
    }

    pub fn open_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) -> Result<()> {
        let library = self.app.open_folder(&path)?;
        self.libraries = self.app.libraries()?;
        self.library_view.show_folder = false;
        self.activate_folder(library, cx);
        Ok(())
    }

    fn select_folder(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        let Some(library) = self
            .libraries
            .iter()
            .find(|library| library.id == id)
            .cloned()
        else {
            return Ok(());
        };
        self.app.select_library(id)?;
        self.activate_folder(library, cx);
        Ok(())
    }

    pub fn activate_folder(
        &mut self,
        library: tagwise_app::RegisteredLibrary,
        cx: &mut Context<Self>,
    ) {
        self.page = Page::Library;
        self.scan = Some(self.app.scan(library.id.clone(), ScanMode::Open));
        self.library = Some(library);
        self.library_view.clear_selection();
        self.review = Default::default();
        self.history = Default::default();
        self.notice.clear();
        self.watch(cx);
    }

    pub fn library_page(&self, cx: &mut Context<Self>) -> Div {
        if self.library.is_none() {
            return card(cx).flex_1().child(
                empty_state(
                    "Open a music folder",
                    "Scan tracks and review proposed tag changes.",
                    Some(IconName::FileMusic),
                )
                .child(
                    Button::new("browse-library")
                        .primary()
                        .icon(IconName::FolderOpen)
                        .label("Browse folders")
                        .disabled(self.library_view.picker_open)
                        .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
                )
                .child(self.folder_field(cx).w_full().max_w(px(460.))),
            );
        }
        let folder_input = self.library_view.show_folder;
        column()
            .flex_1()
            .gap_3()
            .when(folder_input, |view| view.child(self.folder_field(cx)))
            .when(self.library.is_some(), |view| {
                view.child(
                    Toolbar::new("library-toolbar")
                        .content(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.library_view.search)
                                    .prefix(Icon::new(IconName::Search))
                                    .w_full(),
                            ),
                        )
                        .content(
                            Button::new("scan")
                                .outline()
                                .icon(IconName::RefreshCw)
                                .label("Rescan")
                                .disabled(self.busy())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(library) = &this.library {
                                        this.scan = Some(
                                            this.app.scan(library.id.clone(), ScanMode::Refresh),
                                        );
                                        this.error = None;
                                        this.watch(cx);
                                        cx.notify();
                                    }
                                })),
                        )
                        .content(
                            Button::new("organize-tags")
                                .primary()
                                .icon(IconName::Replace)
                                .label("Organize tags")
                                .disabled(self.busy())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_tag_organizer(false, None, window, cx)
                                })),
                        ),
                )
            })
            .child(match &self.library_view.index {
                Some(index) if index.error.is_none() => {
                    let count = self.library_view.matches.len();
                    let table_view = self.library_view.table_view;
                    detail_split(
                        "library-split",
                        card(cx)
                            .flex_1()
                            .child(
                                table_row(cx)
                                    .child(panel_title("Tracks"))
                                    .child(
                                        label(format!("{count} of {}", index.files.len()))
                                            .flex_1()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .when(table_view, |header| {
                                        header.child(self.tracks.columns_menu("track-columns"))
                                    })
                                    .child(view_tabs(
                                        "tracks-view",
                                        table_view,
                                        cx.listener(|this, index: &usize, _, cx| {
                                            this.set_library_view(*index == 1, cx)
                                        }),
                                    )),
                            )
                            .child(if count == 0 {
                                empty(
                                    "No matching tracks",
                                    "Change the search or rescan the folder.",
                                )
                                .into_any_element()
                            } else if table_view {
                                self.tracks.render("Indexed tracks").into_any_element()
                            } else {
                                self.library_view.tree.render().into_any_element()
                            }),
                        self.track_inspector(index, cx),
                        290.,
                    )
                    .into_any_element()
                }
                Some(index) => card(cx)
                    .flex_1()
                    .child(empty(
                        "Index unavailable",
                        index.error.as_deref().unwrap_or_default(),
                    ))
                    .into_any_element(),
                None => card(cx)
                    .flex_1()
                    .child(if self.busy() {
                        empty(
                            "Scanning folder",
                            "Tracks will appear here when the scan is ready.",
                        )
                    } else {
                        empty(
                            "No index loaded",
                            "Rescan to read the tracks in this folder.",
                        )
                    })
                    .into_any_element(),
            })
    }

    fn folder_field(&self, cx: &mut Context<Self>) -> Div {
        row()
            .gap_2()
            .child(Input::new(&self.library_view.folder).flex_1())
            .child(
                Button::new("open-path")
                    .outline()
                    .label("Open path")
                    .disabled(self.busy() || self.library_view.picker_open)
                    .on_click(cx.listener(|this, _, _, cx| this.open_typed_folder(cx))),
            )
    }

    fn track_inspector(&self, index: &LibraryIndex, cx: &mut Context<Self>) -> Div {
        let file = self
            .library_view
            .selected_file
            .as_ref()
            .and_then(|id| index.files.iter().find(|(file, _)| &file.id == id));
        card(cx)
            .flex_1()
            .child(
                table_row(cx)
                    .justify_between()
                    .child(panel_title("Track metadata"))
                    .when_some(file, |row, (file, _)| {
                        let id = file.id.clone();
                        row.child(
                            Button::new("edit-track-tags")
                                .ghost()
                                .label("Edit tags")
                                .disabled(self.busy() || file.missing)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_tag_organizer(false, Some(id.clone()), window, cx)
                                })),
                        )
                    }),
            )
            .child(match file {
                Some((file, artwork)) => scroll("track-inspector")
                    .p_3()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(
                                file.metadata
                                    .tags
                                    .get("title")
                                    .and_then(|values| values.first())
                                    .cloned()
                                    .unwrap_or_else(|| file.path.clone()),
                            ),
                    )
                    .child(label(format!(
                        "{} bytes · {artwork} embedded images",
                        file.state.size
                    )))
                    .when(file.metadata.tags.is_empty(), |view| {
                        view.child(label("No tags"))
                    })
                    .child(DescriptionList::vertical().columns(1).children(
                        file.metadata.tags.iter().map(|(field, values)| {
                            DescriptionItem::new(field.clone()).value(values.join(" · "))
                        }),
                    ))
                    .into_any_element(),
                None => empty("Select a track", "Its indexed tags appear here.").into_any_element(),
            })
    }
}
