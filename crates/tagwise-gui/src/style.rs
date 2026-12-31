use gpui_kit::component::{
    ActiveTheme, Icon,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle},
    resizable::{h_resizable, resizable_panel},
    scroll::{Scrollable, ScrollableElement},
};
use gpui_kit::{App, Div, SharedString, div, prelude::*, px};

pub fn column() -> Div {
    div().flex().flex_col().min_w_0().min_h_0()
}

pub fn row() -> Div {
    div().flex().items_center().min_w_0().min_h_0()
}

pub fn card(cx: &App) -> Div {
    column()
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius_lg)
        .overflow_hidden()
}

pub fn detail_split(
    id: &'static str,
    primary: impl IntoElement,
    detail: impl IntoElement,
    detail_width: f32,
) -> Div {
    column().flex_1().child(
        h_resizable(id)
            .child(
                resizable_panel()
                    .size_range(px(280.)..gpui_kit::Pixels::MAX)
                    .pr_1()
                    .child(primary),
            )
            .child(
                resizable_panel()
                    .size(px(detail_width))
                    .size_range(px(260.)..px(510.))
                    .fixed()
                    .pl_1()
                    .child(detail),
            ),
    )
}

pub fn scroll(id: &'static str) -> Scrollable<Div> {
    column().flex_1().overflow_y_scrollbar().id(id)
}

pub fn label(text: impl Into<SharedString>) -> Div {
    div().text_sm().child(text.into())
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_xl()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn panel_title(text: impl Into<SharedString>) -> Div {
    div()
        .text_sm()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn empty_state(title: &str, message: &str, icon: Option<gpui_kit::assets::IconName>) -> Empty {
    Empty::new().header(
        EmptyHeader::new()
            .when_some(icon, |header, icon| {
                header.media(EmptyMedia::new().child(Icon::new(icon)))
            })
            .title(EmptyTitle::new().child(title.to_owned()))
            .description(EmptyDescription::new().child(message.to_owned())),
    )
}

pub fn empty(title: &str, message: &str) -> Div {
    column().flex_1().child(empty_state(title, message, None))
}

pub fn table_row(cx: &App) -> Div {
    row()
        .w_full()
        .h(px(48.))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
}
