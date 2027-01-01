//! The flat overlay look: colours, icons and the few controls every screen is built from.
use eframe::egui::{
    self, Align2, Color32 as C, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Response,
    Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

pub const SOLID: C = C::from_rgb(22, 22, 22);
pub const RAISE: C = C::from_rgb(28, 28, 28);
pub const FIELD: C = C::from_rgb(40, 40, 40);
pub const TRACK: C = C::from_rgb(74, 74, 74);
pub const INK: C = C::from_rgb(242, 242, 242);
pub const BLUE: [u8; 3] = [98, 176, 234];
pub const VIOLET: [u8; 3] = [176, 140, 255];
pub const WARN: C = C::from_rgb(255, 184, 77);
pub const REC: C = C::from_rgb(255, 92, 92);
pub const ROW: f32 = 60.;
/// A row without a hint under its title.
pub const LINE: f32 = 50.;
pub const BAR: f32 = 52.;
pub const PAD: f32 = 18.;

// Percent of transparency for whatever is being painted now. Opaque surfaces set it to zero.
static CLEAR: AtomicU8 = AtomicU8::new(0);
// The player's colour as 0xRRGGBB, already readable on the dark panel.
static TINT: AtomicU32 = AtomicU32::new(0xb08cff);
fn luminance(c: [u8; 3]) -> f32 {
    let [r, g, b] = c.map(|v| {
        let v = f32::from(v) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}
fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
/// Lighten a colour that would disappear on the panel, keeping its hue.
pub fn readable(mut c: [u8; 3]) -> [u8; 3] {
    let back = luminance([22; 3]);
    while contrast(luminance(c), back) < 4.5 {
        c = c.map(|v| v + ((255 - v) / 12).max(1).min(255 - v));
    }
    c
}
pub fn set_accent(ctx: &egui::Context, rgb: [u8; 3]) {
    let [r, g, b] = readable(rgb);
    let packed = u32::from_be_bytes([0, r, g, b]);
    if TINT.swap(packed, Ordering::Relaxed) != packed {
        ctx.all_styles_mut(tint);
    }
}
fn tint(s: &mut egui::Style) {
    let dark = accent().to_array().map(|v| v / 2);
    s.visuals.selection.bg_fill = C::from_rgb(dark[0], dark[1], dark[2]);
    s.visuals.widgets.active.bg_stroke = Stroke::new(1., accent());
}
pub fn accent() -> C {
    let [_, r, g, b] = TINT.load(Ordering::Relaxed).to_be_bytes();
    C::from_rgb(r, g, b)
}
/// Text and marks on top of the accent colour.
pub fn on_accent() -> C {
    let [r, g, b, _] = accent().to_array();
    let back = luminance([r, g, b]);
    if contrast(back, luminance([7, 19, 28])) >= contrast(back, 1.) {
        C::from_rgb(7, 19, 28)
    } else {
        C::WHITE
    }
}
pub fn set_clear(percent: u8) {
    CLEAR.store(percent.min(100), Ordering::Relaxed)
}
pub fn clear() -> f32 {
    CLEAR.load(Ordering::Relaxed) as f32 / 100.
}
/// Surface colour at the current transparency, but never thinner than `least`.
pub fn surface(color: C, least: f32) -> C {
    color.gamma_multiply((1. - clear()).max(least))
}
pub fn dim() -> C {
    let lift = (clear() * 1.5).min(1.);
    C::from_gray((168. + 87. * lift) as u8)
}
pub fn line() -> C {
    C::from_white_alpha(28)
}
pub fn hover() -> C {
    C::from_white_alpha(20)
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}
pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn install(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions};
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let base = fonts.families[&FontFamily::Proportional].clone();
    for (name, file, family) in [
        ("segoe", "segoeui.ttf", FontFamily::Proportional),
        (
            "segoe-semibold",
            "seguisb.ttf",
            FontFamily::Name("semibold".into()),
        ),
    ] {
        let mut chain = base.clone();
        if let Ok(bytes) = std::fs::read(dir.join(file)) {
            fonts
                .font_data
                .insert(name.into(), FontData::from_owned(bytes).into());
            chain.insert(0, name.into());
        }
        fonts.families.insert(family, chain);
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::ZERO;
        s.spacing.button_padding = vec2(14., 8.);
        s.spacing.interact_size.y = 36.;
        s.spacing.combo_height = 260.;
        for id in s.text_styles.values_mut() {
            id.size = 15.;
        }
        let v = &mut s.visuals;
        v.window_corner_radius = CornerRadius::ZERO;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.window_fill = FIELD;
        v.window_stroke = Stroke::new(1., TRACK);
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow::NONE;
        v.extreme_bg_color = FIELD;
        v.selection.stroke = Stroke::new(1., INK);
        v.override_text_color = Some(INK);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::ZERO;
            w.expansion = 0.;
            w.bg_stroke = Stroke::NONE;
            w.bg_fill = FIELD;
            w.weak_bg_fill = FIELD;
            w.fg_stroke = Stroke::new(1.2, INK);
        }
        v.widgets.hovered.weak_bg_fill = TRACK;
        v.widgets.active.weak_bg_fill = TRACK;
        tint(s);
    });
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Save,
    Done,
    Pen,
    Gear,
    Close,
    Cut,
    Screen,
    Mic,
    Load,
    Audio,
    Folder,
    Play,
    Pause,
    Key,
    Clips,
    Out,
    Chevron,
    ChevronDown,
    Warn,
    Rewind,
    Record,
    Stop,
}
impl Icon {
    // Polylines on a 24 px grid.
    fn lines(self) -> &'static [&'static [(f32, f32)]] {
        match self {
            Self::Save => &[
                &[(12., 4.), (12., 15.)],
                &[(7., 10.5), (12., 15.5), (17., 10.5)],
                &[(5., 20.), (19., 20.)],
            ],
            Self::Done => &[&[(4., 12.), (9., 17.), (20., 6.)]],
            Self::Pen => &[
                &[
                    (4., 20.),
                    (8., 20.),
                    (19., 9.),
                    (15., 5.),
                    (4., 16.),
                    (4., 20.),
                ],
                &[(13., 7.), (17., 11.)],
            ],
            Self::Gear => &[
                &[(4., 7.), (13., 7.)],
                &[(17., 7.), (20., 7.)],
                &[(13., 5.), (17., 5.), (17., 9.), (13., 9.), (13., 5.)],
                &[(4., 17.), (7., 17.)],
                &[(11., 17.), (20., 17.)],
                &[(7., 15.), (11., 15.), (11., 19.), (7., 19.), (7., 15.)],
            ],
            Self::Close => &[&[(6., 6.), (18., 18.)], &[(18., 6.), (6., 18.)]],
            Self::Cut => &[
                &[
                    (8.60, 6.00),
                    (8.25, 7.30),
                    (7.30, 8.25),
                    (6.00, 8.60),
                    (4.70, 8.25),
                    (3.75, 7.30),
                    (3.40, 6.00),
                    (3.75, 4.70),
                    (4.70, 3.75),
                    (6.00, 3.40),
                    (7.30, 3.75),
                    (8.25, 4.70),
                    (8.60, 6.00),
                ],
                &[
                    (8.60, 18.00),
                    (8.25, 19.30),
                    (7.30, 20.25),
                    (6.00, 20.60),
                    (4.70, 20.25),
                    (3.75, 19.30),
                    (3.40, 18.00),
                    (3.75, 16.70),
                    (4.70, 15.75),
                    (6.00, 15.40),
                    (7.30, 15.75),
                    (8.25, 16.70),
                    (8.60, 18.00),
                ],
                &[(8.2, 7.6), (20., 18.)],
                &[(8.2, 16.4), (20., 6.)],
            ],
            Self::Screen => &[
                &[(3., 5.), (21., 5.), (21., 16.), (3., 16.), (3., 5.)],
                &[(12., 16.), (12., 20.)],
                &[(8.5, 20.), (15.5, 20.)],
            ],
            Self::Mic => &[
                &[
                    (9.00, 11.00),
                    (9.00, 6.00),
                    (9.40, 4.50),
                    (10.50, 3.40),
                    (12.00, 3.00),
                    (13.50, 3.40),
                    (14.60, 4.50),
                    (15.00, 6.00),
                    (15.00, 11.00),
                    (14.60, 12.50),
                    (13.50, 13.60),
                    (12.00, 14.00),
                    (10.50, 13.60),
                    (9.40, 12.50),
                    (9.00, 11.00),
                ],
                &[
                    (5.00, 11.00),
                    (5.34, 13.16),
                    (6.34, 15.11),
                    (7.89, 16.66),
                    (9.84, 17.66),
                    (12.00, 18.00),
                    (14.16, 17.66),
                    (16.11, 16.66),
                    (17.66, 15.11),
                    (18.66, 13.16),
                    (19.00, 11.00),
                ],
                &[(12., 18.), (12., 21.)],
            ],
            Self::Load => &[
                &[(3., 19.), (21., 19.)],
                &[(5., 19.), (5., 10.)],
                &[(11., 19.), (11., 5.)],
                &[(17., 19.), (17., 13.)],
            ],
            Self::Audio => &[
                &[
                    (4., 10.),
                    (4., 14.),
                    (7., 14.),
                    (12., 18.),
                    (12., 6.),
                    (7., 10.),
                    (4., 10.),
                ],
                &[(15.5, 9.), (17., 12.), (15.5, 15.)],
                &[(18.5, 6.5), (21., 12.), (18.5, 17.5)],
            ],
            Self::Folder => &[&[
                (3., 6.),
                (9., 6.),
                (11., 8.),
                (21., 8.),
                (21., 19.),
                (3., 19.),
                (3., 6.),
            ]],
            Self::Play => &[&[(8., 5.), (19., 12.), (8., 19.), (8., 5.)]],
            Self::Pause => &[&[(8., 5.), (8., 19.)], &[(16., 5.), (16., 19.)]],
            Self::Key => &[
                &[(3., 7.), (21., 7.), (21., 18.), (3., 18.), (3., 7.)],
                &[(7., 11.), (8., 11.)],
                &[(11.5, 11.), (12.5, 11.)],
                &[(16., 11.), (17., 11.)],
                &[(8., 15.), (16., 15.)],
            ],
            Self::Clips => &[
                &[(3., 5.), (21., 5.), (21., 19.), (3., 19.), (3., 5.)],
                &[(10., 9.), (15., 12.), (10., 15.), (10., 9.)],
            ],
            Self::Out => &[&[(8., 5.), (19., 5.), (19., 16.)], &[(19., 5.), (6., 18.)]],
            Self::Chevron => &[&[(9., 5.), (16., 12.), (9., 19.)]],
            Self::ChevronDown => &[&[(5., 9.), (12., 16.), (19., 9.)]],
            Self::Rewind => &[
                &[(11., 6.), (4., 12.), (11., 18.), (11., 6.)],
                &[(20., 6.), (13., 12.), (20., 18.), (20., 6.)],
            ],
            Self::Record => &[
                &[
                    (20.50, 12.00),
                    (20.08, 14.63),
                    (18.88, 17.00),
                    (17.00, 18.88),
                    (14.63, 20.08),
                    (12.00, 20.50),
                    (9.37, 20.08),
                    (7.00, 18.88),
                    (5.12, 17.00),
                    (3.92, 14.63),
                    (3.50, 12.00),
                    (3.92, 9.37),
                    (5.12, 7.00),
                    (7.00, 5.12),
                    (9.37, 3.92),
                    (12.00, 3.50),
                    (14.63, 3.92),
                    (17.00, 5.12),
                    (18.88, 7.00),
                    (20.08, 9.37),
                    (20.50, 12.00),
                ],
                &[
                    (15.00, 12.00),
                    (14.85, 12.93),
                    (14.43, 13.76),
                    (13.76, 14.43),
                    (12.93, 14.85),
                    (12.00, 15.00),
                    (11.07, 14.85),
                    (10.24, 14.43),
                    (9.57, 13.76),
                    (9.15, 12.93),
                    (9.00, 12.00),
                    (9.15, 11.07),
                    (9.57, 10.24),
                    (10.24, 9.57),
                    (11.07, 9.15),
                    (12.00, 9.00),
                    (12.93, 9.15),
                    (13.76, 9.57),
                    (14.43, 10.24),
                    (14.85, 11.07),
                    (15.00, 12.00),
                ],
            ],
            Self::Stop => &[
                &[
                    (20.50, 12.00),
                    (20.08, 14.63),
                    (18.88, 17.00),
                    (17.00, 18.88),
                    (14.63, 20.08),
                    (12.00, 20.50),
                    (9.37, 20.08),
                    (7.00, 18.88),
                    (5.12, 17.00),
                    (3.92, 14.63),
                    (3.50, 12.00),
                    (3.92, 9.37),
                    (5.12, 7.00),
                    (7.00, 5.12),
                    (9.37, 3.92),
                    (12.00, 3.50),
                    (14.63, 3.92),
                    (17.00, 5.12),
                    (18.88, 7.00),
                    (20.08, 9.37),
                    (20.50, 12.00),
                ],
                &[(9., 9.), (15., 9.), (15., 15.), (9., 15.), (9., 9.)],
            ],
            Self::Warn => &[
                &[(12., 4.), (21., 20.), (3., 20.), (12., 4.)],
                &[(12., 10.), (12., 15.)],
                &[(12., 17.), (12., 18.)],
            ],
        }
    }
}
pub fn icon(p: &Painter, center: Pos2, size: f32, icon: Icon, color: C) {
    let origin = center - Vec2::splat(size / 2.);
    let k = size / 24.;
    let shade = (clear() * 1.5).min(1.);
    for points in icon.lines() {
        let at: Vec<_> = points
            .iter()
            .map(|(x, y)| origin + vec2(x * k, y * k))
            .collect();
        if shade > 0. {
            for (w, a) in [(5., 70.), (3.2, 150.)] {
                p.line(
                    at.clone(),
                    Stroke::new(w, C::from_black_alpha((a * shade) as u8)),
                );
            }
        }
        p.line(at, Stroke::new(1.35, color));
    }
}
/// The filled mark of Rewind.
pub fn logo(p: &Painter, center: Pos2, size: f32, color: C) {
    let origin = center - Vec2::splat(size / 2.);
    let shade = (clear() * 1.5).min(1.);
    for shape in crate::logo::SHAPE {
        let points: Vec<_> = shape
            .iter()
            .map(|(x, y)| origin + vec2(*x, *y) * (size / 48.))
            .collect();
        let edge = Stroke::new(2., C::from_black_alpha((150. * shade) as u8));
        p.add(egui::Shape::convex_polygon(points, color, edge));
    }
}
/// Text that stays readable when the panel behind it is transparent.
pub fn text(p: &Painter, at: Pos2, anchor: Align2, s: &str, font: FontId, color: C) -> Rect {
    fit(p, at, anchor, s, font, color, f32::INFINITY)
}
pub fn fit(
    p: &Painter,
    at: Pos2,
    anchor: Align2,
    s: &str,
    font: FontId,
    color: C,
    width: f32,
) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(s.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.));
    let galley = p.layout_job(job);
    let rect = anchor.anchor_size(at, galley.size());
    let shade = (clear() * 1.6).min(1.);
    if shade > 0. {
        for (r, a) in [(2., 60.), (1., 150.)] {
            let c = C::from_black_alpha((a * shade) as u8);
            for (x, y) in [
                (-r, 0.),
                (r, 0.),
                (0., -r),
                (0., r),
                (-r, -r),
                (r, r),
                (r, -r),
                (-r, r),
            ] {
                p.galley_with_override_text_color(rect.min + vec2(x, y), galley.clone(), c);
            }
        }
    }
    p.galley(rect.min, galley, color);
    rect
}
/// Hover, press and keyboard focus feedback shared by all controls.
pub fn feedback(ui: &Ui, rect: Rect, r: &Response) {
    if r.is_pointer_button_down_on() {
        ui.painter().rect_filled(rect, 0, C::from_white_alpha(34));
    } else if r.hovered() {
        ui.painter().rect_filled(rect, 0, hover());
    }
    if r.has_focus() {
        ui.painter()
            .rect_stroke(rect, 0, Stroke::new(2., accent()), StrokeKind::Inside);
    }
}
pub enum End {
    None,
    Icon(Icon),
    Fold(bool),
    Switch(bool),
}
pub fn row(ui: &mut Ui, glyph: Icon, tint: C, title: &str, sub: &str, end: End) -> Response {
    let height = if sub.is_empty() { LINE } else { ROW };
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    feedback(ui, rect, &r);
    let right = match end {
        End::None => PAD,
        End::Switch(_) => PAD + 48.,
        _ => PAD + 30.,
    };
    row_text(ui.painter(), rect, glyph, tint, title, sub, right);
    let at = pos2(rect.right() - PAD - 9., rect.center().y);
    match end {
        End::None => {}
        End::Icon(i) => icon(ui.painter(), at, 18., i, INK),
        End::Fold(open) => icon(
            ui.painter(),
            at,
            16.,
            if open {
                Icon::ChevronDown
            } else {
                Icon::Chevron
            },
            INK,
        ),
        End::Switch(on) => paint_switch(
            ui.painter(),
            Rect::from_center_size(pos2(rect.right() - PAD - 18., rect.center().y), SWITCH),
            on,
        ),
    }
    r
}
pub fn row_text(p: &Painter, rect: Rect, glyph: Icon, tint: C, title: &str, sub: &str, right: f32) {
    icon(
        p,
        pos2(rect.left() + PAD + 10., rect.center().y),
        20.,
        glyph,
        tint,
    );
    let x = rect.left() + PAD + 36.;
    let w = rect.right() - right - x;
    let c = rect.center().y;
    if sub.is_empty() {
        fit(p, pos2(x, c), Align2::LEFT_CENTER, title, font(15.), INK, w);
    } else {
        fit(
            p,
            pos2(x, c - 1.),
            Align2::LEFT_BOTTOM,
            title,
            font(15.),
            INK,
            w,
        );
        fit(
            p,
            pos2(x, c + 1.),
            Align2::LEFT_TOP,
            sub,
            font(13.),
            dim(),
            w,
        );
    }
}
pub const SWITCH: Vec2 = vec2(36., 20.);
fn paint_switch(p: &Painter, rect: Rect, on: bool) {
    let knob = Rect::from_min_size(
        rect.min + vec2(if on { 20. } else { 4. }, 4.),
        vec2(12., 12.),
    );
    if on {
        p.rect_filled(rect, 0, accent());
        p.rect_filled(knob, 0, on_accent());
    } else {
        p.rect_filled(rect, 0, C::from_black_alpha(90));
        p.rect_stroke(
            rect,
            0,
            Stroke::new(1., C::from_gray(125)),
            StrokeKind::Inside,
        );
        p.rect_filled(knob, 0, dim());
    }
}
pub fn switch(ui: &mut Ui, on: &mut bool) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(46., 44.), Sense::click());
    paint_switch(
        ui.painter(),
        Rect::from_center_size(rect.center(), SWITCH),
        *on,
    );
    if r.has_focus() {
        ui.painter()
            .rect_stroke(rect, 0, Stroke::new(2., accent()), StrokeKind::Inside);
    }
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r
}
pub fn icon_button(ui: &mut Ui, glyph: Icon, on: bool, hint: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(44., BAR), Sense::click());
    feedback(ui, rect, &r);
    icon(
        ui.painter(),
        rect.center(),
        20.,
        glyph,
        if on { accent() } else { INK },
    );
    if hint.is_empty() {
        r
    } else {
        r.on_hover_text(hint)
    }
}
/// One cell of a tab strip. The caller chooses the width.
pub fn tab(ui: &mut Ui, width: f32, label: &str, on: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 44.), Sense::click());
    feedback(ui, rect, &r);
    let enabled = ui.is_enabled();
    let color = if on && enabled {
        INK
    } else if enabled {
        dim()
    } else {
        dim().gamma_multiply(0.5)
    };
    text(
        ui.painter(),
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font(15.),
        color,
    );
    if on {
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.), rect.max),
            0,
            accent(),
        );
    }
    r
}
/// Tabs sized by their text, laid out left to right.
pub fn tabs(ui: &mut Ui, items: &[(&str, bool)]) -> Option<usize> {
    let widths: Vec<_> = items
        .iter()
        .map(|(label, _)| {
            ui.painter()
                .layout_no_wrap((*label).into(), font(15.), INK)
                .size()
                .x
                + 24.
        })
        .collect();
    let (rect, _) = ui.allocate_exact_size(vec2(widths.iter().sum(), 44.), Sense::hover());
    let mut inner = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Min)),
    );
    let mut hit = None;
    for (i, ((label, on), width)) in items.iter().zip(widths).enumerate() {
        if tab(&mut inner, width, label, *on).clicked() {
            hit = Some(i);
        }
    }
    hit
}
pub fn slider(
    ui: &mut Ui,
    width: f32,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(width, 44.), Sense::click_and_drag());
    let (low, high) = (*range.start(), *range.end());
    let rail = Rect::from_center_size(rect.center(), vec2(width - 12., 3.));
    let mut next = *value;
    if let Some(p) = r.interact_pointer_pos() {
        next = low + (high - low) * ((p.x - rail.left()) / rail.width()).clamp(0., 1.);
    }
    if r.has_focus() {
        ui.input(|i| {
            next += i.num_presses(egui::Key::ArrowRight) as f32
                - i.num_presses(egui::Key::ArrowLeft) as f32
        });
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                r.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            )
        });
    }
    let next = next.round().clamp(low, high);
    if next != *value {
        *value = next;
        r.mark_changed();
    }
    let part = (*value - low) / (high - low);
    let p = ui.painter();
    p.rect_filled(rail, 0, TRACK);
    let mut on = rail;
    on.set_width(rail.width() * part);
    p.rect_filled(on, 0, accent());
    p.rect_filled(
        Rect::from_center_size(
            pos2(rail.left() + rail.width() * part, rail.center().y),
            vec2(12., 22.),
        ),
        0,
        if r.has_focus() { accent() } else { INK },
    );
    r
}
pub fn button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.into(),
        if primary { semibold(15.) } else { font(15.) },
        if primary { on_accent() } else { INK },
    );
    let size = vec2(
        galley.size().x + if primary { 48. } else { 28. },
        if primary { BAR } else { 40. },
    );
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let fill = match (primary, r.hovered()) {
        (true, false) => accent(),
        (true, true) => accent().lerp_to_gamma(C::WHITE, 0.25),
        (false, false) => FIELD,
        (false, true) => TRACK,
    };
    ui.painter()
        .rect_filled(rect, 0, if enabled { fill } else { FIELD });
    ui.painter()
        .galley(rect.center() - galley.size() / 2., galley, INK);
    if r.has_focus() {
        ui.painter()
            .rect_stroke(rect, 0, Stroke::new(2., INK), StrokeKind::Inside);
    }
    r
}
pub fn note(ui: &mut Ui, s: &str, color: C) {
    ui.add(egui::Label::new(egui::RichText::new(s).size(13.).color(color)).wrap());
}
pub fn hline(ui: &Ui, y: f32) {
    let r = ui.max_rect();
    ui.painter().rect_filled(
        Rect::from_min_max(pos2(r.left(), y), pos2(r.right(), y + 1.)),
        0,
        line(),
    );
}
/// A horizontal level or a history bar.
pub fn meter(p: &Painter, rect: Rect, level: f32) {
    p.rect_filled(rect, 0, TRACK);
    let mut on = rect;
    on.set_width(rect.width() * level.clamp(0., 1.));
    p.rect_filled(on, 0, INK);
}
#[test]
fn any_colour_stays_readable() {
    assert_eq!(readable(BLUE), BLUE);
    let back = luminance([22; 3]);
    for c in [
        [0, 0, 0],
        [0, 0, 255],
        [120, 0, 0],
        [22, 22, 22],
        [255, 255, 255],
    ] {
        assert!(contrast(luminance(readable(c)), back) >= 4.5, "{c:?}");
    }
    let [r, _, b] = readable([0, 0, 255]);
    assert!(b > r, "hue kept");
}
