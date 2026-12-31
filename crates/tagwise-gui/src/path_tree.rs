use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Icon,
    list::ListItem,
    tab::TabBar,
    tree::{Tree, TreeItem, TreeState},
};
use gpui_kit::{Context, Div, Entity, ScrollStrategy, SharedString, prelude::*, px};

use crate::{desktop::Desktop, style::*};

#[derive(Default)]
struct PathNode {
    folder: bool,
    children: BTreeMap<String, PathNode>,
    entries: Vec<TreeItem>,
}

impl PathNode {
    fn insert(&mut self, path: &str, folder: bool, entry: Option<TreeItem>) {
        let mut node = self;
        for part in Path::new(path).components() {
            node.folder = true;
            node = node
                .children
                .entry(part.as_os_str().to_string_lossy().into_owned())
                .or_default();
        }
        node.folder |= folder;
        node.entries.extend(entry);
    }

    fn items(
        self,
        parent: &Path,
        expanded: &HashSet<SharedString>,
        expand_all: bool,
    ) -> Vec<TreeItem> {
        let mut children: Vec<_> = self.children.into_iter().collect();
        children.sort_by(|(a, left), (b, right)| right.folder.cmp(&left.folder).then(a.cmp(b)));
        self.entries
            .into_iter()
            .chain(children.into_iter().map(|(name, node)| {
                let path = parent.join(&name);
                let prefix = if node.folder { "folder" } else { "file" };
                let id = SharedString::from(format!("{prefix}:{}", path.display()));
                let open = expand_all || expanded.contains(&id);
                let folder = node.folder;
                let children = node.items(&path, expanded, expand_all);
                TreeItem::new(id, name)
                    .folder(folder || !children.is_empty())
                    .expanded(open)
                    .children(children)
            }))
            .collect()
    }
}

pub struct PathTree(Entity<TreeState>);

impl PathTree {
    pub fn new(
        cx: &mut Context<Desktop>,
        select: impl Fn(&mut Desktop, &str, &mut Context<Desktop>) + 'static,
    ) -> Self {
        let state = cx.new(|cx| TreeState::new(cx));
        cx.observe(&state, move |desktop, tree, cx| {
            let item = tree.read(cx).selected_item().map(|item| item.id.clone());
            select(desktop, item.as_deref().unwrap_or_default(), cx);
        })
        .detach();
        Self(state)
    }

    pub fn replace<'a>(
        &self,
        root: &'static str,
        paths: impl IntoIterator<Item = (&'a str, bool, Option<TreeItem>)>,
        selected: Option<SharedString>,
        expand_all: bool,
        cx: &mut Context<Desktop>,
    ) {
        let mut tree = PathNode::default();
        for (path, folder, entry) in paths {
            tree.insert(path, folder, entry);
        }
        self.0.update(cx, |state, cx| {
            let expanded = (0..)
                .map_while(|index| state.entry(index))
                .filter(|entry| entry.is_expanded())
                .map(|entry| entry.item().id.clone())
                .collect();
            state.set_items(
                vec![
                    TreeItem::new("folder:", root)
                        .folder(true)
                        .expanded(true)
                        .children(tree.items(Path::new(""), &expanded, expand_all)),
                ],
                cx,
            );
            if let Some(id) = selected {
                if state.index_of(&id).is_none() {
                    state.reveal_item(&id, ScrollStrategy::Top, cx);
                }
                state.set_selected_index(state.index_of(&id), cx);
            }
        });
    }

    pub fn reveal(&self, id: SharedString, cx: &mut Context<Desktop>) {
        self.0.update(cx, |state, cx| {
            state.reveal_item(&id, ScrollStrategy::Top, cx);
            state.set_selected_index(state.index_of(&id), cx);
        });
    }

    pub fn render(&self) -> Div {
        column()
            .flex_1()
            .p_2()
            .child(Tree::new(&self.0, |_, entry, _, _, cx| {
                let expandable = entry.is_folder();
                let expanded = entry.is_expanded();
                let name = entry.item().label.clone();
                let icon = if entry.item().id.starts_with("proposal:") {
                    IconName::FileText
                } else if entry.item().id.starts_with("file:") {
                    IconName::File
                } else if expanded {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                };
                ListItem::new(entry.item().id.clone())
                    .accessibility_label(name.clone())
                    .child(
                        row()
                            .gap_2()
                            .pl(px((entry.depth() as f32 * 16.).min(128.)))
                            .child(row().w(px(14.)).flex_shrink_0().when(expandable, |row| {
                                row.child(
                                    Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(px(12.))
                                    .text_color(cx.theme().muted_foreground),
                                )
                            }))
                            .child(Icon::new(icon).size(px(15.)).flex_shrink_0())
                            .child(label(name).min_w_0().truncate()),
                    )
            }))
    }
}

pub fn view_tabs(
    id: &'static str,
    table_view: bool,
    select: impl Fn(&usize, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> TabBar {
    TabBar::new(id)
        .pill()
        .child("Tree")
        .child("Table")
        .selected_index(usize::from(table_view))
        .on_click(select)
}
