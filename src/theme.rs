//! The look of the window, same on Windows and Linux.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontFamily, RichText, Sense, Shape, Stroke, TextEdit, Ui, pos2, vec2,
};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(13, 13, 17);
pub const SIDE: Color32 = Color32::from_rgb(18, 18, 23);
pub const PANEL: Color32 = Color32::from_rgb(23, 23, 29);
pub const LINE: Color32 = Color32::from_rgb(38, 38, 47);
pub const TEXT: Color32 = Color32::from_rgb(240, 240, 245);
pub const MUTED: Color32 = Color32::from_rgb(152, 152, 166);
pub const RUBY: Color32 = Color32::from_rgb(214, 31, 69);
pub const ERROR: Color32 = Color32::from_rgb(255, 140, 130);
pub const GREEN: Color32 = Color32::from_rgb(61, 214, 140);

/// Regular and bold files of the system font. Without any, egui's own font is used.
const FONTS: [(&str, &str); 6] = [
    (r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\seguisb.ttf"),
    ("/usr/share/fonts/noto/NotoSans-Regular.ttf", "/usr/share/fonts/noto/NotoSans-SemiBold.ttf"),
    ("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf"),
    ("/usr/share/fonts/google-noto/NotoSans-Regular.ttf", "/usr/share/fonts/google-noto/NotoSans-Bold.ttf"),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
    ("/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"),
];

pub fn open<A: eframe::App + 'static>(
    create: impl FnOnce(&eframe::CreationContext) -> A,
) -> Result<(), Box<dyn std::error::Error>> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("ruby-remote") // matches ruby-remote.desktop
            .with_icon(icon)
            .with_inner_size([980.0, 640.0])
            .with_min_inner_size([420.0, 480.0]),
        centered: true,
        persist_window: false,
        persistence_path: Some(crate::net::config_dir().join("panel.ron")),
        ..Default::default()
    };
    eframe::run_native(
        "Ruby Remote",
        options,
        Box::new(|cc| {
            install(&cc.egui_ctx);
            Ok(Box::new(create(cc)))
        }),
    )?;
    Ok(())
}

fn bold_family() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).family(bold_family())
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(bold_family(), fallback);
    let found = FONTS.iter().find_map(|(r, b)| Some((std::fs::read(r).ok()?, std::fs::read(b).ok()?)));
    if let Some((regular, bold)) = found {
        for (name, family, data) in [("regular", FontFamily::Proportional, regular), ("bold", bold_family(), bold)] {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(data)));
            fonts.families.get_mut(&family).unwrap().insert(0, name.into());
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        for font in style.text_styles.values_mut() {
            font.size = 15.0;
        }
        style.spacing.item_spacing = vec2(10.0, 10.0);
        style.spacing.button_padding = vec2(16.0, 9.0);
        style.spacing.interact_size.y = 36.0;
        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.extreme_bg_color = BG;
        v.selection.bg_fill = RUBY;
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.window_corner_radius = CornerRadius::same(16);
        v.menu_corner_radius = CornerRadius::same(10);
        let w = &mut v.widgets;
        for (state, fill, edge) in [
            (&mut w.noninteractive, PANEL, LINE),
            (&mut w.inactive, Color32::from_rgb(34, 34, 42), LINE),
            (&mut w.hovered, Color32::from_rgb(44, 44, 54), Color32::from_rgb(74, 74, 88)),
            (&mut w.active, Color32::from_rgb(54, 54, 66), RUBY),
            (&mut w.open, Color32::from_rgb(44, 44, 54), Color32::from_rgb(74, 74, 88)),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, edge);
            state.fg_stroke = Stroke::new(1.5, TEXT);
            state.corner_radius = CornerRadius::same(10);
            state.expansion = 0.0;
        }
    });
}

/// The ruby gradient, as a small texture: egui only fills rounded rectangles with one colour.
pub fn gradient(ctx: &egui::Context) -> egui::TextureHandle {
    let pixels = (0..64 * 16).map(|i| {
        let t = (i % 64) as f32 / 63.0 * 0.75 + (i / 64) as f32 / 15.0 * 0.25;
        Color32::from_rgb(228, 36, 78).lerp_to_gamma(Color32::from_rgb(92, 14, 66), t)
    });
    let image = egui::ColorImage::new([64, 16], pixels.collect());
    ctx.load_texture("gradient", image, egui::TextureOptions::LINEAR)
}

pub fn gradient_card(ui: &mut Ui, texture: &egui::TextureHandle, content: impl FnOnce(&mut Ui)) {
    let background = ui.painter().add(Shape::Noop);
    let rect = egui::Frame::new()
        .inner_margin(26.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        })
        .response
        .rect;
    let uv = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let shape = egui::epaint::RectShape::filled(rect, 16, Color32::WHITE).with_texture(texture.id(), uv);
    ui.painter().set(background, shape);
}

pub fn card(ui: &mut Ui, title: &str, content: impl FnOnce(&mut Ui)) {
    let frame = egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(16).inner_margin(24.0);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(bold(title, 18.0));
        content(ui);
    });
}

pub fn main_button(ui: &mut Ui, text: &str) -> bool {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, fill) in [
            (&mut w.inactive, RUBY),
            (&mut w.hovered, Color32::from_rgb(234, 52, 90)),
            (&mut w.active, Color32::from_rgb(180, 24, 56)),
        ] {
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
        }
        ui.add_sized([ui.available_width(), 46.0], egui::Button::new(bold(text, 16.0))).clicked()
    })
    .inner
}

/// A full width text field with its label above.
pub fn field(ui: &mut Ui, label: &str, text: &mut String, hint: &str, secret: bool) -> egui::Response {
    let label = ui.label(muted(label));
    let edit = TextEdit::singleline(text)
        .password(secret)
        .hint_text(hint)
        .margin(egui::Margin::symmetric(14, 8))
        .align(egui::Align2::LEFT_CENTER);
    ui.add_sized([ui.available_width(), 44.0], edit).labelled_by(label.id)
}

/// Label on the left, animated switch on the right. Returns true when it was flipped.
pub fn switch(ui: &mut Ui, on: &mut bool, text: &str) -> bool {
    let (rect, mut response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, true, *on, text));
    let t = ui.ctx().animate_bool_responsive(response.id, *on);
    let painter = ui.painter();
    let font = egui::FontId::proportional(15.0);
    painter.text(rect.left_center(), egui::Align2::LEFT_CENTER, text, font, TEXT);
    let track = egui::Rect::from_min_size(pos2(rect.right() - 46.0, rect.center().y - 13.0), vec2(46.0, 26.0));
    painter.rect_filled(track, 13, Color32::from_rgb(56, 56, 68).lerp_to_gamma(RUBY, t));
    painter.circle_filled(pos2(track.left() + 13.0 + 20.0 * t, track.center().y), 9.0, Color32::WHITE);
    if response.has_focus() {
        painter.rect_stroke(track.expand(3.0), 16, Stroke::new(1.5, TEXT), egui::StrokeKind::Outside);
    }
    response.changed()
}

pub fn status(ui: &mut Ui, text: &str, ready: bool) {
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 4.5, if ready { GREEN } else { MUTED });
        ui.label(muted(text).size(13.0));
    });
}

pub fn notice(ui: &mut Ui, text: &str) {
    let frame = egui::Frame::new().fill(ERROR.gamma_multiply(0.12)).corner_radius(10).inner_margin(14.0);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(text).color(ERROR));
    });
}
