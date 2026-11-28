//! Draws the launcher: port of `PlatformWindow::draw`
//! (`src/window_cairo_impl.cpp`). Everything is painted directly; there are no
//! egui widgets, so egui never takes focus or consumes keys.

use crate::metrics::{
    BORDER_WIDTH, CORNER_RADIUS, DESCRIPTION_SPACING, INPUT_TEXT_MARGIN, Metrics, TEXT_MARGIN,
};
use crate::spans::split_highlights;
use eframe::egui::{
    Color32, FontId, Galley, Painter, Pos2, Rect, Stroke, StrokeKind, TextFormat, Ui, Vec2,
    text::{LayoutJob, TextWrapping},
};
use khala_app::layout::{format_file_count, pagination_text};
use khala_app::{App, AppMode, State};
use khala_core::config::{Color, Config};
use khala_core::highlight::match_positions;
use std::sync::Arc;

pub fn color32(c: Color) -> Color32 {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(byte(c.r), byte(c.g), byte(c.b), byte(c.a))
}

const ERROR_BACKGROUND: Color32 = Color32::from_rgb(255, 204, 204);
const ERROR_BORDER: Color32 = Color32::from_rgb(204, 0, 0);
const ERROR_TEXT: Color32 = Color32::from_rgb(179, 0, 0);
const SCAN_DONE: Color32 = Color32::from_rgb(0, 204, 0);
const SCANNING: Color32 = Color32::from_rgb(230, 230, 0);

/// What to show in the input strip when not typing: placeholder, error
/// summary or the context menu title
pub fn input_display_text(state: &State) -> String {
    match &state.mode {
        AppMode::Error => format!(
            "Encountered {} error(s). Press any key to dismiss.",
            state.items.len()
        ),
        AppMode::ContextMenu { title, .. } => format!("{title} \u{203a} Actions"),
        _ if state.input.is_empty() => {
            let total = state.last_file_update.as_ref().map_or(0, |u| u.total_files);
            format!(
                "Search {} files... (prefix > for utility actions, ! for applications)",
                format_file_count(total)
            )
        }
        _ => state.input.clone(),
    }
}

/// Stands for a check mark, which egui's default fonts lack (nor "⟳"): it's
/// drawn as lines
pub const SCAN_DONE_MARK: &str = "\u{2713}";

/// The right-aligned status text (scan state, match count or page range)
pub fn status_text(state: &State) -> Option<(String, Color32)> {
    if !matches!(state.mode, AppMode::FileSearch { .. }) {
        return None;
    }
    let update = state.last_file_update.as_ref()?;
    if update.total_files == 0 {
        return None;
    }
    let text = if state.input.is_empty() {
        if update.scan_complete {
            SCAN_DONE_MARK
        } else {
            "..."
        }
        .to_owned()
    } else if update.total_matches == 0 {
        "0".to_owned()
    } else {
        pagination_text(
            state.visible_offset,
            state.max_visible_items,
            state.items.len(),
            update.total_matches,
        )
    };
    let color = if update.scan_complete {
        SCAN_DONE
    } else {
        SCANNING
    };
    Some((text, color))
}

/// "Ctrl+1".."Ctrl+0" for the first ten visible rows, or the item's own hotkey
pub fn hotkey_hint(state: &State, index: usize) -> String {
    if let Some(hotkey) = state.items[index].hotkey {
        hotkey.to_string()
    } else if index >= state.visible_offset
        && index < state.visible_offset + 10
        && !state.has_errors()
    {
        format!("Ctrl+{}", (index - state.visible_offset + 1) % 10)
    } else {
        String::new()
    }
}

struct Style {
    font: FontId,
}

impl Style {
    fn plain_job(&self, text: &str, color: Color32, max_width: f32) -> LayoutJob {
        let mut job = LayoutJob::default();
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: self.font.clone(),
                color,
                ..Default::default()
            },
        );
        limit_width(&mut job, max_width);
        job
    }

    /// Matched characters are underlined (egui's default fonts have no bold)
    fn highlighted_job(
        &self,
        text: &str,
        positions: &[usize],
        color: Color32,
        max_width: f32,
    ) -> LayoutJob {
        let mut job = LayoutJob::default();
        for (run, matched) in split_highlights(text, positions) {
            job.append(
                run,
                0.0,
                TextFormat {
                    font_id: self.font.clone(),
                    color,
                    underline: if matched {
                        Stroke::new(1.5, color)
                    } else {
                        Stroke::NONE
                    },
                    ..Default::default()
                },
            );
        }
        limit_width(&mut job, max_width);
        job
    }
}

/// One row, ellipsized at the end when too wide
fn limit_width(job: &mut LayoutJob, max_width: f32) {
    job.wrap = TextWrapping {
        max_width: max_width.max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
}

fn centered_y(top: f32, height: f32, galley: &Galley) -> f32 {
    top + (height - galley.size().y) / 2.0
}

/// Paints the whole window; returns nothing, the caller sizes the window to
/// [`Metrics::window_height`].
pub fn draw(ui: &Ui, app: &App, metrics: &Metrics, width: f32, max_visible: usize) {
    let painter = ui.painter();
    let config = app.config();
    let state = app.state();
    let theme = &config.theme;
    let style = Style {
        font: FontId::proportional(metrics.font_size),
    };

    let window_height = metrics.window_height(state.items.len(), max_visible);
    let window = Rect::from_min_size(Pos2::ZERO, Vec2::new(width, window_height));
    painter.rect_filled(window, CORNER_RADIUS, color32(theme.background));
    painter.rect_stroke(
        window.shrink(0.5),
        CORNER_RADIUS,
        Stroke::new(1.0, color32(theme.input_background)),
        StrokeKind::Inside,
    );

    let content_width = width - 2.0 * BORDER_WIDTH;
    draw_input(painter, &style, config, state, metrics, content_width);
    draw_rows(painter, &style, app, metrics, content_width, max_visible);
}

fn draw_input(
    painter: &Painter,
    style: &Style,
    config: &Config,
    state: &State,
    metrics: &Metrics,
    content_width: f32,
) {
    let theme = &config.theme;
    let has_errors = state.has_errors();
    let strip = Rect::from_min_size(
        Pos2::new(BORDER_WIDTH, BORDER_WIDTH),
        Vec2::new(content_width, metrics.input_height()),
    );
    let (fill, border) = if has_errors {
        (ERROR_BACKGROUND, ERROR_BORDER)
    } else {
        (color32(theme.input_background), color32(theme.selection))
    };
    painter.rect_filled(strip, CORNER_RADIUS, fill);
    painter.rect_stroke(
        strip,
        CORNER_RADIUS,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let text_color = if has_errors {
        ERROR_TEXT
    } else {
        color32(theme.text)
    };
    let text_x = strip.left() + INPUT_TEXT_MARGIN;
    let in_input_modes = !matches!(state.mode, AppMode::ContextMenu { .. } | AppMode::Error);

    // Keep the status text and the typed text from overlapping
    let status = status_text(state).map(|(text, color)| {
        // The check mark is drawn, so measure a stand-in
        let measured = if text == SCAN_DONE_MARK { "00" } else { &text };
        let galley = painter.layout_job(style.plain_job(measured, color, f32::INFINITY));
        (galley, color, text == SCAN_DONE_MARK)
    });
    let status_width = status
        .as_ref()
        .map_or(0.0, |(g, ..)| g.size().x + INPUT_TEXT_MARGIN);
    let max_text_width = content_width - 2.0 * INPUT_TEXT_MARGIN - status_width;

    let text = input_display_text(state);
    let galley = painter.layout_job(style.plain_job(&text, text_color, max_text_width));
    let text_y = centered_y(strip.top(), strip.height(), &galley);
    painter.galley(Pos2::new(text_x, text_y), galley.clone(), text_color);

    if let Some((status_galley, color, is_check)) = status {
        let x = strip.right() - status_galley.size().x - INPUT_TEXT_MARGIN;
        let y = centered_y(strip.top(), strip.height(), &status_galley);
        if is_check {
            let (w, h) = (status_galley.size().x, status_galley.size().y);
            let at = |fx: f32, fy: f32| Pos2::new(x + fx * w, y + fy * h);
            painter.add(eframe::egui::Shape::line(
                vec![at(0.1, 0.55), at(0.38, 0.8), at(0.9, 0.25)],
                Stroke::new(2.0, color),
            ));
        } else {
            painter.galley(Pos2::new(x, y), status_galley, color);
        }
    }

    if in_input_modes {
        let before = &state.input[..state.cursor.min(state.input.len())];
        let offset = if before.is_empty() {
            0.0
        } else {
            painter
                .layout_job(style.plain_job(before, text_color, f32::INFINITY))
                .size()
                .x
        };
        let x = (text_x + offset).min(text_x + max_text_width.max(0.0));
        painter.line_segment(
            [Pos2::new(x, text_y), Pos2::new(x, text_y + galley.size().y)],
            Stroke::new(1.0, color32(theme.text)),
        );
    }
}

fn draw_rows(
    painter: &Painter,
    style: &Style,
    app: &App,
    metrics: &Metrics,
    content_width: f32,
    max_visible: usize,
) {
    let config = app.config();
    let state = app.state();
    let theme = &config.theme;
    let query = app.highlight_query().filter(|q| !q.is_empty());
    let highlights = |text: &str| -> Vec<usize> {
        query
            .as_deref()
            .map(|q| match_positions(text.as_bytes(), q))
            .unwrap_or_default()
    };

    let end = (state.visible_offset + max_visible).min(state.items.len());
    for index in state.visible_offset..end {
        let item = &state.items[index];
        // The warning sign isn't in egui's default fonts
        let title_text = item.title.replace('\u{26a0}', "!");
        let top = metrics.row_top(index - state.visible_offset);
        let selected = index == state.selected;
        let row = Rect::from_min_size(
            Pos2::new(BORDER_WIDTH, top),
            Vec2::new(content_width, metrics.item_height()),
        );
        if selected {
            painter.rect_filled(row, CORNER_RADIUS, color32(theme.selection));
        }
        let (text_color, description_color) = if selected {
            (
                color32(theme.selection_text),
                color32(theme.selection_description),
            )
        } else {
            (color32(theme.text), color32(theme.description))
        };

        // The hint on the right keeps its width; title and description share
        // the rest
        let hint = hotkey_hint(state, index);
        let hint_galley: Option<Arc<Galley>> = (!hint.is_empty())
            .then(|| painter.layout_job(style.plain_job(&hint, description_color, f32::INFINITY)));
        let hint_reserved = hint_galley
            .as_ref()
            .map_or(0.0, |g| g.size().x + DESCRIPTION_SPACING);
        let left = BORDER_WIDTH + TEXT_MARGIN;

        let title_width = content_width - 2.0 * TEXT_MARGIN - hint_reserved;
        let title = painter.layout_job(style.highlighted_job(
            &title_text,
            &highlights(&title_text),
            text_color,
            title_width,
        ));
        let y = centered_y(top, metrics.item_height(), &title);
        let used_by_title = title.size().x;
        painter.galley(Pos2::new(left, y), title, text_color);

        if !item.description.is_empty() {
            let available = title_width - used_by_title - DESCRIPTION_SPACING;
            if available > 0.0 {
                let description = painter.layout_job(style.highlighted_job(
                    &item.description,
                    &highlights(&item.description),
                    description_color,
                    available,
                ));
                let dy = centered_y(top, metrics.item_height(), &description);
                painter.galley(
                    Pos2::new(left + used_by_title + DESCRIPTION_SPACING, dy),
                    description,
                    description_color,
                );
            }
        }

        if let Some(hint) = hint_galley {
            let x = BORDER_WIDTH + content_width - hint.size().x - TEXT_MARGIN;
            let hy = centered_y(top, metrics.item_height(), &hint);
            painter.galley(Pos2::new(x, hy), hint, description_color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;
    use khala_core::actions::{Command, Item};

    fn item(hotkey: Option<&str>) -> Item {
        Item {
            title: "t".into(),
            description: String::new(),
            path: None,
            command: Command::Noop,
            hotkey: hotkey.map(|h| h.parse().unwrap()),
        }
    }

    fn state_with(items: Vec<Item>) -> State {
        let mut s = State::new(vec![], false);
        s.items = items;
        s
    }

    #[test]
    fn color_conversion() {
        let c = color32(Color {
            r: 1.0,
            g: 0.5,
            b: 0.0,
            a: 1.0,
        });
        assert_eq!(c, Color32::from_rgb(255, 128, 0));
    }

    #[test]
    fn hints_number_the_first_ten_visible_rows() {
        let mut s = state_with((0..30).map(|_| item(None)).collect());
        assert_eq!(hotkey_hint(&s, 0), "Ctrl+1");
        assert_eq!(hotkey_hint(&s, 9), "Ctrl+0");
        assert_eq!(hotkey_hint(&s, 10), "");
        s.visible_offset = 5;
        assert_eq!(hotkey_hint(&s, 4), "");
        assert_eq!(hotkey_hint(&s, 5), "Ctrl+1");
        assert_eq!(hotkey_hint(&s, 14), "Ctrl+0");
    }

    #[test]
    fn own_hotkey_wins_and_errors_have_no_hints() {
        let mut s = state_with(vec![item(Some("Ctrl+R")), item(None)]);
        assert_eq!(hotkey_hint(&s, 0), "Ctrl+R");
        assert_eq!(hotkey_hint(&s, 1), "Ctrl+2");
        s.push_error("boom");
        assert_eq!(hotkey_hint(&s, 0), "");
    }

    #[test]
    fn input_text_per_mode() {
        let mut s = state_with(vec![]);
        assert!(input_display_text(&s).starts_with("Search 0 files..."));
        s.input = "abc".into();
        assert_eq!(input_display_text(&s), "abc");
        s.mode = AppMode::ContextMenu {
            title: "a.txt".into(),
            selected_file: "a.txt".into(),
        };
        assert_eq!(input_display_text(&s), "a.txt \u{203a} Actions");
        let mut s = state_with(vec![]);
        s.push_error("x");
        s.push_error("y");
        assert_eq!(
            input_display_text(&s),
            "Encountered 2 error(s). Press any key to dismiss."
        );
    }

    #[test]
    fn no_status_without_scan_info() {
        let s = state_with(vec![]);
        assert!(status_text(&s).is_none());
    }

    #[test]
    fn draws_without_a_window() {
        use khala_app::AppOptions;
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            index_roots: [dir.path().to_path_buf()].into(),
            ..Config::default()
        };
        let mut app = App::new(
            config,
            AppOptions {
                history_path: Some(dir.path().join("history.txt")),
                desktop_apps: Some(vec![]),
                startup_errors: vec!["bad config".into()],
                ..Default::default()
            },
            Arc::new(|| {}),
        );
        let metrics = Metrics::new(app.config().font_size);
        let ctx = egui::Context::default();
        let frame = |app: &App| {
            let mut out = ctx.run_ui(Default::default(), |ui| draw(ui, app, &metrics, 800.0, 10));
            out.textures_delta.clear();
            out.shapes.len()
        };
        assert!(app.state().has_errors());
        assert!(frame(&app) > 0);
        // The first input only dismisses the errors
        app.handle(khala_app::Input::Text(">".into()));
        app.handle(khala_app::Input::Text(">".into()));
        assert!(app.state().items.len() > 1);
        assert!(frame(&app) > 0);
        // The glyphs we draw must exist in egui's default fonts
        let font = FontId::proportional(14.0);
        ctx.fonts_mut(|f| {
            for glyph in ["\u{203a}", "\u{2026}"] {
                assert!(f.has_glyphs(&font, glyph), "missing {glyph}");
            }
        });
        app.shutdown();
    }
}
