mod appearance;
mod desktop;
mod grid;
mod library;
mod path_tree;
mod producers;
mod review;
mod settings;
mod style;

use gpui_kit::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};

fn main() -> anyhow::Result<()> {
    let backend = tagwise_app::App::open()?;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            appearance::register_palettes(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1240.), px(780.)), cx);
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Tagwise".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(980.), px(590.))),
                app_id: Some("tagwise-gui".into()),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, move |window, cx| {
                let view = cx.new(|cx| desktop::Desktop::new(backend, window, cx));
                let appearance = view.downgrade();
                window
                    .observe_window_appearance(move |window, cx| {
                        let _ = appearance.update(cx, |desktop, cx| {
                            desktop.settings.theme.system_changed(window, cx);
                        });
                    })
                    .detach();
                let desktop = view.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    desktop
                        .update(cx, |desktop, cx| desktop.can_close(cx))
                        .unwrap_or(true)
                });
                view
            });
            cx.spawn(async move |cx| {
                let result = open.await;
                cx.update(|cx| match result {
                    Ok(_) => cx.activate(true),
                    Err(error) => {
                        eprintln!("Tagwise could not open a window: {error:#}");
                        cx.quit();
                    }
                });
            })
            .detach();
        });
    Ok(())
}
