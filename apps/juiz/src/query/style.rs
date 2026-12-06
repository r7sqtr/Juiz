//! Colors and small drawings of the SQL workspace from `design/design-system/tokens.json` that the shared palette
//! has no slot for.

use gpui_kit::*;


/// The extra design colors, for the light or dark appearance.
pub(super) struct ExtraColors {
    /// Link text, such as EXPORT.
    pub accent_text: Hsla,
    /// The ground of a selected row in a focused list.
    pub strong_selection: Hsla,
}

/// The extra design colors of the current appearance.
pub(super) fn extra_colors(cx: &App) -> ExtraColors {
    let colors = crate::theme::palette(cx);
    ExtraColors { accent_text: colors.link, strong_selection: colors.accent }
}

/// A filled triangle pointing right, the play symbol of RUN, `size` points square.
pub(super) fn play_symbol(size: Pixels, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let left = bounds.left() + size * 0.25;
            let right = bounds.left() + size * (20. / 24.);
            let top = bounds.top() + size * (4. / 24.);
            let bottom = bounds.top() + size * (20. / 24.);
            let mut path = PathBuilder::fill();
            path.move_to(point(left, top));
            path.line_to(point(right, bounds.top() + size * 0.5));
            path.line_to(point(left, bottom));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .flex_none()
    .size(size)
}

/// Text and symbols on the accent color and on a strongly selected row.
pub(super) fn on_accent(cx: &App) -> Hsla {
    crate::theme::palette(cx).on_accent
}
