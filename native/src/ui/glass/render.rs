//! 背景只绘制一遍清晰层。磨砂仅在面板内按同一屏幕坐标采样，缩放窗口时无需重新解码。
use super::*;
use egui::epaint::{RectShape, Shape};
use egui::{TextureHandle, TextureId, TextureOptions};

#[derive(Clone)]
pub(super) struct Textures {
    sharp: TextureHandle,
    blurred: TextureHandle,
    luminance: f32,
}

impl Textures {
    pub(super) fn upload(ctx: &egui::Context, source: &Wallpaper) -> Self {
        let layer = |img: &image::RgbaImage| {
            let size = [img.width() as usize, img.height() as usize];
            ctx.load_texture(
                "本机壁纸",
                egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                TextureOptions::LINEAR,
            )
        };
        let samples = source.blurred.pixels().step_by((source.blurred.len() / 4096).max(1));
        let (sum, count) = samples.fold((0., 0_u32), |(sum, count), pixel| {
            let [r, g, b, _] = pixel.0;
            (sum + color([r, g, b]).intensity(), count + 1)
        });
        Self {
            sharp: layer(&source.sharp),
            blurred: layer(&source.blurred),
            luminance: sum / count.max(1) as f32,
        }
    }
}

// 无壁纸时使用程序渐变而非用户图片；两种宽度对应边缘清楚和扩散后的光带。
fn gradient(ctx: &egui::Context, dark: bool) -> Textures {
    let base = if dark { [17, 21, 43] } else { [231, 237, 255] };
    let cold = if dark { [51, 80, 151] } else { [158, 204, 252] };
    let violet = if dark { [109, 76, 155] } else { [182, 166, 246] };
    let pink = if dark { [124, 69, 117] } else { [252, 209, 232] };
    let light = if dark { [85, 111, 184] } else { [255, 255, 255] };
    let size = [320, 200];
    let layer = |diffuse: f32| {
        let mut pixels = Vec::with_capacity(size[0] * size[1]);
        for row in 0..size[1] {
            let y = row as f32 / size[1] as f32;
            for col in 0..size[0] {
                let x = col as f32 / size[0] as f32;
                let glow = |a: f32, b: f32, w: f32, h: f32| {
                    (-((x - a) / w).powi(2) - ((y - b) / h).powi(2)).exp()
                };
                let ribbon = |d: f32| {
                    let width = if d < 0. { 0.21 } else { 0.012 };
                    (-(d / (width + diffuse)).powi(2)).exp() * (1. - 4. * diffuse)
                };
                let hue = mix(base, cold, 0.94 * glow(0.12, 0.68, 0.55, 0.52));
                let hue = mix(hue, violet, 0.92 * glow(0.88, 0.15, 0.44, 0.6));
                let hue = mix(hue, pink, 0.94 * glow(0.99, 0.75, 0.47, 0.47));
                let hue = mix(hue, light, 0.86 * ribbon(y + 0.69 * x * x - 0.78));
                let hue = mix(hue, light, 0.64 * ribbon(0.66 - y - 1.55 * (x - 0.49).powi(2)));
                pixels.push(color(hue));
            }
        }
        ctx.load_texture(
            "雾光渐变",
            egui::ColorImage::new(size, pixels),
            TextureOptions::LINEAR,
        )
    };
    Textures { sharp: layer(0.), blurred: layer(0.08), luminance: if dark { 0.28 } else { 0.88 } }
}

pub(super) type GradientRx = mpsc::Receiver<(bool, Textures)>;

#[derive(Clone, Copy)]
pub(in crate::ui) struct Skin {
    prefs: GlassPrefs,
    dark: bool,
    screen: Rect,
    crop: Rect,
    layers: Option<(TextureId, TextureId)>,
    luminance: f32,
    pub(in crate::ui) palette: Palette,
}

impl Skin {
    pub(in crate::ui) fn radius(self) -> f32 {
        self.prefs.radius
    }

    pub(in crate::ui) fn plate(self, rect: Rect, radius: f32) -> Shape {
        self.surface(rect, radius, false, Stroke::NONE)
    }
}

fn key() -> Id {
    Id::new("本帧玻璃材质")
}

pub(in crate::ui) fn skin(ctx: &egui::Context) -> Option<Skin> {
    ctx.data(|data| data.get_temp(key()))
}

fn color([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn mix(a: [u8; 3], b: [u8; 3], ratio: f32) -> [u8; 3] {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * ratio).round() as u8)
}

fn film(tint: [u8; 3], dark: bool) -> Color32 {
    let level = color(tint).intensity();
    if dark {
        let weight = if level > 0. { (0.12 / level).min(0.46) } else { 0.46 };
        let shade = tint.map(|v| (v as f32 * weight) as u8);
        color(mix([9, 14, 36], shade, 0.53))
    } else {
        color(mix([255; 3], tint, (0.26 / (1. - level).max(0.01)).min(0.72)))
    }
}

fn palette_for(prefs: GlassPrefs, dark: bool) -> Palette {
    let mut p = theme::colors(dark);
    let text = if dark { [251, 251, 255] } else { [25, 30, 58] };
    let mut accent = color(prefs.accent);
    // 自选强调色过浅或过深时，只调整作为前景文字的版本。
    let level = accent.intensity();
    if dark && level < 0.72 {
        accent = accent.lerp_to_gamma(Color32::WHITE, (0.72 - level) / (1. - level));
    } else if !dark && level > 0.38 {
        accent = accent.lerp_to_gamma(color([16, 19, 46]), (level - 0.38) / level);
    }
    p.text = color(text);
    p.panel = film(prefs.tint, dark);
    p.rail = p.panel;
    p.muted = p.panel.lerp_to_gamma(p.text, if dark { 0.83 } else { 0.76 });
    p.primary = color(prefs.accent);
    p.accent = accent;
    p.faint = p.panel.lerp_to_gamma(accent, if dark { 0.13 } else { 0.07 });
    p.soft = p.panel.lerp_to_gamma(accent, if dark { 0.23 } else { 0.14 });
    p.bg = p.panel.lerp_to_gamma(accent, 0.036);
    p.border = p.text.gamma_multiply(if dark { 0.17 } else { 0.13 });
    p.good = if dark { color([140, 228, 251]) } else { color([19, 97, 151]) };
    p
}

// 等比铺满；焦点为裁切余量的分配比例，不改变图像纵横比。
pub(super) fn crop(size: Vec2, viewport: Vec2, prefs: GlassPrefs) -> Rect {
    let scale = (viewport.x / size.x).max(viewport.y / size.y);
    let span = (viewport / (size * scale)).min(Vec2::splat(1.));
    let origin = (Vec2::splat(1.) - span) * vec2(prefs.focus_x, prefs.focus_y);
    Rect::from_min_size(origin.to_pos2(), span)
}

impl Appearance {
    fn ensure_gradient(&mut self, ctx: &egui::Context, dark: bool) {
        if let Some(rx) = &self.gradient_rx {
            match rx.try_recv() {
                Ok(pair) => self.gradient = Some(pair),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                    return;
                }
                Err(_) => self.warning = Some("渐变加载失败，请重新打开外观。".into()),
            }
            self.gradient_rx = None;
        }
        if self.gradient.as_ref().is_some_and(|(d, _)| *d == dark) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        if std::thread::Builder::new().name("外观渐变".into()).spawn(move || {
            let _ = tx.send((dark, gradient(&ctx, dark)));
            ctx.request_repaint();
        }).is_ok() {
            self.gradient_rx = Some(rx);
        }
    }

    pub(in crate::ui) fn begin_frame(&mut self, ctx: &egui::Context, dark: bool) {
        let look = self.draft.as_ref().map_or(&self.saved, |d| &d.look);
        let prefs = look.prefs;
        let prior = skin(ctx);
        if !prefs.enabled {
            if prior.is_some() {
                ctx.data_mut(|d| d.remove::<Skin>(key()));
                theme::set_style(ctx, dark);
            }
            self.gradient = None;
            self.gradient_rx = None;
            return;
        }
        let photo = look.photo.clone();
        if prefs.wallpaper == WallpaperSource::None {
            self.ensure_gradient(ctx, dark);
        }
        let image = photo.as_ref().or_else(|| self.gradient.as_ref().map(|(_, t)| t));
        let screen = ctx.content_rect();
        let palette = palette_for(prefs, dark);
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(screen, 0., palette.bg);
        let state = Skin {
            prefs,
            dark,
            screen,
            crop: image.map_or(Rect::ZERO, |t| crop(t.sharp.size_vec2(), screen.size(), prefs)),
            layers: image.map(|t| (t.sharp.id(), t.blurred.id())),
            luminance: image.map_or(0.5, |t| t.luminance * prefs.brightness),
            palette,
        };
        ctx.data_mut(|d| d.insert_temp(key(), state));
        if prior.is_none_or(|s| s.dark != dark || s.prefs.tint != prefs.tint
            || s.prefs.accent != prefs.accent || s.prefs.radius != prefs.radius)
        {
            theme::set_style(ctx, dark);
        }
        if let Some((sharp, _)) = state.layers {
            painter.add(state.image(screen, 0., sharp, 1.));
            if prefs.wallpaper != WallpaperSource::None || prefs.brightness < 0.75 {
                painter.add(state.ambient());
            }
        }
    }
}

impl Skin {
    // 页标题和次级文字直接落在靠左的渐变光带上，不给每个标题套独立底框。
    // 光带随可用宽度衰减至零；远端自然透出原图，不按内容或图片主体改排版。
    fn ambient(self) -> Shape {
        let mut mesh = egui::Mesh::default();
        let (ink, strength) = if self.dark {
            (color([17, 21, 52]), 0.77)
        } else {
            (color([247, 248, 255]), if self.prefs.brightness < 0.75 { 0.85 } else { 0.58 })
        };
        let w = self.screen.width();
        let left = (380. / w).clamp(0.26, 0.48);
        for (index, (x, weight)) in [
            (0., 0.60), (left * 0.6, 0.96), (left, 1.), (left + 0.12, 0.84),
            (left + 0.23, 0.48), (left + 0.33, 0.14), (left + 0.44, 0.),
        ].into_iter().enumerate() {
            let x = self.screen.left() + w * x;
            let shade = ink.gamma_multiply(weight * strength);
            mesh.colored_vertex(pos2(x, self.screen.top()), shade);
            mesh.colored_vertex(pos2(x, self.screen.bottom()), shade);
            if index > 0 {
                let n = index as u32 * 2;
                mesh.add_triangle(n - 2, n, n - 1);
                mesh.add_triangle(n - 1, n, n + 1);
            }
        }
        Shape::mesh(mesh)
    }

    fn image(self, rect: Rect, radius: f32, id: TextureId, alpha: f32) -> Shape {
        let project = |at: Pos2| self.crop.min + (at - self.screen.min) / self.screen.size() * self.crop.size();
        let uv = Rect::from_min_max(project(rect.min), project(rect.max));
        let image = |c| Shape::Rect(RectShape::filled(rect, radius, c).with_texture(id, uv));
        let brightness = self.prefs.brightness;
        let normal = image(Color32::from_gray((brightness.min(1.) * 255.).round() as u8).gamma_multiply(alpha));
        if brightness <= 1. {
            normal
        } else {
            let extra = ((brightness - 1.) * 255. * alpha).round() as u8;
            Shape::Vec(vec![normal, image(Color32::from_rgb_additive(extra, extra, extra))])
        }
    }

    fn surface(self, rect: Rect, radius: f32, floating: bool, edge: Stroke) -> Shape {
        let radius = radius.min(rect.height() * 0.5).min(rect.width() * 0.5).max(0.);
        let mut shapes = Vec::with_capacity(6);
        let shadow = egui::Shadow {
            offset: [0, if floating { 7 } else { 3 }],
            blur: if floating { 26 } else { 13 },
            spread: 0,
            color: Color32::from_rgba_unmultiplied(23, 26, 68, if self.dark || floating { 43 } else { 21 }),
        };
        shapes.push(Shape::Rect(shadow.as_shape(rect, radius)));
        // 浮层要隔开底下的文字，但仍然显示同一局部的磨砂图案。
        if let Some((sharp, blurred)) = self.layers {
            // PNG 可以包含全透明区；先垫与背景相同的纸色，不能把后面的文字透进弹层。
            shapes.push(Shape::rect_filled(rect, radius, self.palette.bg));
            if self.prefs.blur < 1. {
                shapes.push(self.image(rect, radius, sharp, 1.));
            }
            if self.prefs.blur > 0. {
                shapes.push(self.image(rect, radius, blurred, self.prefs.blur));
            }
        }
        // 把夜色和浅色底衬限制在材质内，留在外面的原图保持用户设置的亮度。
        // 底衬只保护可读性，调色层仍严格使用不透明度，不拿模糊代替透明。
        let strength = if self.dark { self.luminance } else { 1. - self.luminance };
        let protection = ((strength - 0.2) * 1.65).clamp(0., 1.) * (0.62 - self.prefs.opacity * 0.32);
        let backing = if self.dark { color([9, 15, 42]) } else { Color32::WHITE }.gamma_multiply(protection);
        shapes.push(Shape::rect_filled(rect, radius, backing));
        let tint = self.palette.panel;
        let opacity = if floating { self.prefs.opacity.max(0.84) } else { self.prefs.opacity };
        shapes.push(Shape::rect_filled(rect, radius, tint.gamma_multiply(opacity)));
        let rim = if !edge.is_empty() && edge.color != self.palette.border {
            edge
        } else {
            Stroke::new(1_f32, Color32::from_white_alpha(if self.dark { 43 } else if floating { 100 } else { 155 }))
        };
        shapes.push(Shape::rect_stroke(rect, radius, rim, egui::StrokeKind::Inside));
        if !floating && edge.width <= 1. && rect.width() > 2. * radius + 20. {
            let a = rect.left_top() + vec2(radius + 3., 0.7);
            let b = rect.right_top() + vec2(-radius - 3., 0.7);
            shapes.push(Shape::line_segment([a, b], Stroke::new(0.75_f32, Color32::from_white_alpha(if self.dark { 55 } else { 160 }))));
        }
        Shape::Vec(shapes)
    }
}

pub(in crate::ui) fn plate(ui: &Ui, rect: Rect, radius: f32) {
    if let Some(s) = skin(ui.ctx()) {
        ui.painter().add(s.plate(rect, radius));
    }
}

// 在 egui 最终裁切前，只替换本应用本帧调色板中的面板底色。
// 不重排控件、不触碰业务绘图、图像和文字；窗口、菜单、滚动区沿用各自的裁切范围。
pub(in crate::ui) fn finish_frame(ctx: &egui::Context) {
    let Some(state) = skin(ctx) else { return };
    let ids = ctx.memory(|m| m.layer_ids().collect::<Vec<_>>());
    ctx.graphics_mut(|layers| {
        for id in ids {
            let Some(list) = layers.get_mut(id) else { continue };
            let floating = id.order != egui::Order::Background;
            let count = list.all_entries().len();
            for i in 0..count {
                list.mutate_shape(egui::layers::ShapeIdx(i), |entry| {
                    frost(&mut entry.shape, state, floating, entry.clip_rect);
                });
            }
        }
    });
}

fn frost(shape: &mut Shape, state: Skin, floating: bool, clip: Rect) {
    match shape {
        Shape::Vec(shapes) => {
            for part in shapes {
                frost(part, state, floating, clip);
            }
        }
        Shape::Rect(r) if r.fill == state.palette.panel
            && r.brush.is_none()
            && r.fill.a() == 255
            && !r.stroke.is_empty()
            && r.rect.width() >= 85.
            && r.rect.height() >= 43.
            && clip.intersects(r.rect) =>
        {
            *shape = state.surface(r.rect, state.radius(), floating, r.stroke);
        }
        _ => {}
    }
}
