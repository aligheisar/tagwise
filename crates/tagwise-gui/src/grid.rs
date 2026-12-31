use std::cmp::Reverse;

use gpui_kit::component::{
    ActiveTheme, SelectionKey, Sizable,
    button::Button,
    menu::{DropdownMenu, PopupMenuItem},
    table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState},
    tag::Tag,
};
use gpui_kit::{App, Context, Entity, IntoElement, SharedString, Window, div, prelude::*, px};

use crate::desktop::Desktop;

type Row = [SharedString; 3];

pub struct Grid(Entity<TableState<GridData>>);

struct GridData {
    headers: [&'static str; 3],
    rows: Vec<(usize, Row)>,
    order: [usize; 3],
    shown: [bool; 3],
    sort: Option<(usize, ColumnSort)>,
}

impl Grid {
    pub fn new(
        headers: [&'static str; 3],
        window: &mut Window,
        cx: &mut Context<Desktop>,
        select: impl Fn(&mut Desktop, Option<usize>) + 'static,
    ) -> Self {
        let table = cx.new(|cx| {
            TableState::new(
                GridData {
                    headers,
                    rows: Vec::new(),
                    order: [0, 1, 2],
                    shown: [true; 3],
                    sort: None,
                },
                window,
                cx,
            )
            .col_selectable(false)
            .col_movable(true)
            .sortable(true)
        });
        cx.subscribe(&table, move |desktop, table, event, cx| {
            match event {
                TableEvent::SelectRow(row) => {
                    let source = table.read(cx).delegate().rows.get(*row).map(|row| row.0);
                    select(desktop, source);
                }
                TableEvent::ClearSelection => select(desktop, None),
                _ => return,
            }
            cx.notify();
        })
        .detach();
        Self(table)
    }

    pub fn replace(&self, rows: Vec<Row>, selected: Option<usize>, cx: &mut Context<Desktop>) {
        self.0.update(cx, |table, cx| {
            let data = table.delegate_mut();
            data.rows = rows.into_iter().enumerate().collect();
            data.sort_rows();
            table.refresh(cx);
            if let Some(row) = selected.and_then(|source| table.delegate().position(source)) {
                table.set_selected_row(row, cx);
            } else {
                table.clear_selection(cx);
                table.scroll_to_row(0, cx);
            }
        });
    }

    pub(crate) fn reveal(&self, source: usize, cx: &mut Context<Desktop>) {
        self.0.update(cx, |table, cx| {
            if let Some(index) = table.delegate().position(source) {
                table.set_selected_row(index, cx);
                table.scroll_to_row(index, cx);
            }
        });
    }

    pub fn clear_selection(&self, cx: &mut Context<Desktop>) {
        self.0.update(cx, |table, cx| table.clear_selection(cx));
    }

    pub fn columns_menu(&self, id: &'static str) -> impl IntoElement {
        let table = self.0.clone();
        Button::new(id)
            .outline()
            .label("Columns")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, cx| {
                let data = table.read(cx).delegate();
                let (order, shown, headers) = (data.order, data.shown, data.headers);
                let visible = shown.iter().filter(|&&value| value).count();
                order.into_iter().fold(menu, |menu, index| {
                    let table = table.clone();
                    menu.item(
                        PopupMenuItem::new(headers[index])
                            .checked(shown[index])
                            .disabled(shown[index] && visible == 1)
                            .on_click(move |_, _, cx| {
                                table.update(cx, |table, cx| {
                                    let data = table.delegate_mut();
                                    data.shown[index] = !data.shown[index];
                                    if !data.shown[index]
                                        && data.sort.is_some_and(|(active, _)| active == index)
                                    {
                                        data.sort = None;
                                        data.sort_rows();
                                    }
                                    table.refresh(cx);
                                });
                            }),
                    )
                })
            })
    }

    pub fn render(&self, name: &'static str) -> impl IntoElement {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(DataTable::new(&self.0).accessibility_label(name))
    }
}

impl GridData {
    fn columns(&self) -> impl Iterator<Item = usize> + '_ {
        self.order.into_iter().filter(|&index| self.shown[index])
    }

    fn field(&self, column: usize) -> usize {
        self.columns().nth(column).expect("visible column")
    }

    fn position(&self, source: usize) -> Option<usize> {
        self.rows.iter().position(|row| row.0 == source)
    }

    fn sort_rows(&mut self) {
        match self.sort {
            Some((column, ColumnSort::Ascending)) => {
                self.rows
                    .sort_by_cached_key(|(index, cells)| (cells[column].to_lowercase(), *index));
            }
            Some((column, ColumnSort::Descending)) => {
                self.rows.sort_by_cached_key(|(index, cells)| {
                    (Reverse(cells[column].to_lowercase()), *index)
                });
            }
            _ => self.rows.sort_unstable_by_key(|row| row.0),
        }
    }
}

impl TableDelegate for GridData {
    fn columns_count(&self, _: &App) -> usize {
        self.columns().count()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn row_key(&self, row: usize, _: &App) -> Option<SelectionKey> {
        self.rows
            .get(row)
            .map(|(index, _)| SelectionKey::from(*index as u64))
    }

    fn column(&self, column: usize, _: &App) -> Column {
        let field = self.field(column);
        let name = self.headers[field];
        Column::new(name, name)
            .width(px(match name {
                "Artist" => 120.,
                "Change" => 112.,
                "Status" => 82.,
                _ => 96.,
            }))
            .min_width(px(60.))
            .resizable(false)
            .movable(true)
            .sort(
                self.sort
                    .filter(|(active, _)| *active == field)
                    .map_or(ColumnSort::Default, |(_, direction)| direction),
            )
    }

    fn fill_column(&self, column: usize, _: &App) -> bool {
        let fill = if self.shown[0] { 0 } else { self.field(0) };
        self.field(column) == fill
    }

    fn move_column(
        &mut self,
        from: usize,
        to: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        let mut columns: Vec<_> = self.columns().collect();
        let field = columns.remove(from);
        columns.insert(to, field);
        let mut columns = columns.into_iter();
        for field in &mut self.order {
            if self.shown[*field] {
                *field = columns.next().expect("visible column");
            }
        }
    }

    fn perform_sort(
        &mut self,
        column: usize,
        sort: ColumnSort,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        self.sort = (sort != ColumnSort::Default).then(|| (self.field(column), sort));
        self.sort_rows();
    }

    fn render_th(
        &mut self,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .text_color(cx.theme().muted_foreground)
            .child(self.headers[self.field(column)])
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        self.rows
            .get(row)
            .map(|(_, cells)| cells[self.field(column)].clone())
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let field = self.field(column);
        let value = self.rows[row].1[field].clone();
        let mut cell = div().w_full().truncate();
        if field == 2 {
            let tag = match value.as_ref() {
                "Accepted" | "Applied" | "Indexed" => Tag::success(),
                "Rejected" | "Conflict" | "Failed" => Tag::danger(),
                "Missing" | "Uncertain" => Tag::warning(),
                _ => Tag::secondary(),
            };
            cell = cell
                .flex()
                .items_center()
                .child(tag.outline().small().child(value));
        } else {
            cell = cell.child(value);
        }
        cell
    }
}
