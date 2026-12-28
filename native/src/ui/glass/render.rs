//! 背景只绘制一遍清晰层。磨砂仅在面板内按同一屏幕坐标采样，缩放窗口时无需重新解码。
use super::*;
use curve::Outline;
use egui::epaint::Shape;
use egui::{TextureHandle, TextureId, TextureOptions};

#[path = "legibility.rs"]
mod legibility;

const GRID_X: usize = 33;
const GRID_Y: usize = 21;
type LightMap = [u8; GRID_X * GRID_Y];

#[derive(Clone)]
pub(super) struct Textures {
    sharp: TextureHandle,
    blurred: TextureHandle,
    lift: TextureHandle,
    luminance: f32,
    lights: Option<Arc<LightMap>>,
    contrast: Option<Arc<legibility::Samples>>,
}

impl Textures {
    // 低分辨率的中间调增益只计算一次，提亮时不对已经接近白点的区域重复加白。
    fn lift_map(ctx: &egui::Context, soft: &egui::ColorImage) -> TextureHandle {
        let pixels = soft
            .pixels
            .iter()
            .map(|pixel| {
                let [r, g, b, a] = pixel.to_array();
                let gain =
                    |c: u8| ((2 * c as u32 * a.saturating_sub(c) as u32) / (a as u32).max(1)) as u8;
                Color32::from_rgb(gain(r), gain(g), gain(b))
            })
            .collect();
        ctx.load_texture(
            "玻璃中间调",
            egui::ColorImage::new(soft.size, pixels),
            TextureOptions::LINEAR,
        )
    }

    pub(super) fn upload(ctx: &egui::Context, source: &Wallpaper) -> Self {
        let layer = |img: &image::RgbaImage, diffuse: bool| {
            let size = [img.width() as usize, img.height() as usize];
            let mut image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            if diffuse {
                // 仅对已散射的低频小纹理补偿色彩损失，保留原图与本机副本。
                for pixel in &mut image.pixels {
                    let [r, g, b, a] = pixel.to_array();
                    let grey = (54 * r as i32 + 183 * g as i32 + 19 * b as i32) / 256;
                    let pigment =
                        |v: u8| (v as i32 + (v as i32 - grey) * 2 / 5).clamp(0, a as i32) as u8;
                    *pixel =
                        Color32::from_rgba_premultiplied(pigment(r), pigment(g), pigment(b), a);
                }
            }
            image
        };
        // 在工作线程取一张低分辨率亮度表；实时调参不读回显存，也不重做解码。
        let lights: LightMap = std::array::from_fn(|i| {
            let x = (source.blurred.width() - 1) * (i % GRID_X) as u32 / (GRID_X - 1) as u32;
            let y = (source.blurred.height() - 1) * (i / GRID_X) as u32 / (GRID_Y - 1) as u32;
            let [r, g, b, alpha] = source.blurred.get_pixel(x, y).0;
            (color([r, g, b]).intensity() * alpha as f32).round() as u8
        });
        let sum: u32 = lights.iter().map(|&n| n as u32).sum();
        let blurred = layer(&source.blurred, true);
        Self {
            sharp: ctx.load_texture(
                "本机壁纸",
                layer(&source.sharp, false),
                TextureOptions::LINEAR,
            ),
            lift: Self::lift_map(ctx, &blurred),
            blurred: ctx.load_texture("磨砂采样", blurred, TextureOptions::LINEAR),
            luminance: sum as f32 / (255. * lights.len() as f32),
            lights: Some(Arc::new(lights)),
            contrast: Some(Arc::new(legibility::Samples::read(source))),
        }
    }
}

// 无壁纸时使用程序渐变而非用户图片；两种宽度对应边缘清楚和扩散后的光带。
fn gradient(ctx: &egui::Context, dark: bool) -> Textures {
    let base = if dark { [17, 21, 43] } else { [231, 237, 255] };
    let cold = if dark { [51, 80, 151] } else { [158, 204, 252] };
    let violet = if dark {
        [109, 76, 155]
    } else {
        [182, 166, 246]
    };
    let pink = if dark {
        [124, 69, 117]
    } else {
        [252, 209, 232]
    };
    let light = if dark {
        [85, 111, 184]
    } else {
        [255, 255, 255]
    };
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
                let hue = mix(
                    hue,
                    light,
                    0.64 * ribbon(0.66 - y - 1.55 * (x - 0.49).powi(2)),
                );
                pixels.push(color(hue));
            }
        }
        egui::ColorImage::new(size, pixels)
    };
    let blurred = layer(0.08);
    Textures {
        sharp: ctx.load_texture("雾光渐变", layer(0.), TextureOptions::LINEAR),
        lift: Textures::lift_map(ctx, &blurred),
        blurred: ctx.load_texture("渐变磨砂", blurred, TextureOptions::LINEAR),
        luminance: if dark { 0.28 } else { 0.88 },
        lights: None,
        contrast: None,
    }
}

pub(super) type GradientRx = mpsc::Receiver<(bool, Textures)>;

#[derive(Clone, Copy)]
pub(in crate::ui) struct Skin {
    prefs: GlassPrefs,
    dark: bool,
    screen: Rect,
    crop: Rect,
    layers: Option<(TextureId, TextureId)>,
    lift: Option<TextureId>,
    exposure: legibility::Exposure,
    luminance: f32,
    feather: f32,
    pub(in crate::ui) palette: Palette,
}

impl Skin {
    fn is_card(self, r: &egui::epaint::RectShape) -> bool {
        r.fill == self.palette.panel
            && r.brush.is_none()
            && r.fill.a() == 255
            && !r.stroke.is_empty()
            && r.rect.width() >= 85.
            && r.rect.height() >= 43.
    }
    pub(in crate::ui) fn link_ink(self) -> Color32 {
        let target = if self.dark {
            Color32::WHITE
        } else {
            color([8, 14, 47])
        };
        self.palette
            .accent
            .lerp_to_gamma(target, if self.dark { 0.54 } else { 0.48 })
    }
    pub(in crate::ui) fn radius(self) -> f32 {
        self.prefs.radius
    }

    pub(in crate::ui) fn outer_radius(self) -> f32 {
        self.radius() * 1.38
    }

    pub(in crate::ui) fn control_radius(self) -> f32 {
        (self.radius() * 0.56).min(12.)
    }

    // 选中底在原玻璃上增减明度，避免固定色正好与壁纸采样色重合。
    pub(in crate::ui) fn active_fill(self) -> Color32 {
        let p = self.palette;
        if self.dark {
            p.accent
                .lerp_to_gamma(Color32::WHITE, 0.25)
                .gamma_multiply(0.23)
        } else {
            p.accent.gamma_multiply(0.15)
        }
    }

    pub(in crate::ui) fn active_ink(self) -> Color32 {
        let p = self.palette;
        if self.dark {
            p.text
        } else {
            p.accent.lerp_to_gamma(p.text, 0.22)
        }
    }

    pub(in crate::ui) fn indicator(self) -> Color32 {
        let p = self.palette;
        if self.dark {
            p.accent.lerp_to_gamma(Color32::WHITE, 0.38)
        } else {
            p.accent
        }
    }

    pub(in crate::ui) fn tool_ink(self) -> Color32 {
        self.palette
            .muted
            .lerp_to_gamma(self.palette.text, if self.dark { 0.47 } else { 0.20 })
    }

    pub(in crate::ui) fn nav_ink(self) -> Color32 {
        let p = self.palette;
        if self.dark {
            // 只补偿透过亮壁纸的次级菜单，不用调亮整条侧栏。
            let glare = ((self.luminance - 0.3) / 0.5).clamp(0., 1.);
            p.secondary().lerp_to_gamma(p.text, 0.11 + 0.36 * glare)
        } else {
            p.secondary()
        }
    }

    pub(in crate::ui) fn plate(self, rect: Rect, radius: f32) -> Shape {
        self.surface(rect, radius, Role::Rail, Stroke::NONE)
    }

    pub(in crate::ui) fn quiet(self, rect: Rect) -> Shape {
        self.surface(rect, self.radius() * 0.72, Role::Note, Stroke::NONE)
    }

    pub(in crate::ui) fn card(self, rect: Rect) -> Shape {
        self.surface(rect, self.radius(), Role::Summary, Stroke::NONE)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Rail,
    Card,
    Summary,
    Note,
    Floating,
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
        let weight = if level > 0. {
            (0.12 / level).min(0.46)
        } else {
            0.46
        };
        let shade = tint.map(|v| (v as f32 * weight) as u8);
        color(mix([7, 12, 34], shade, 0.38))
    } else {
        color(mix(
            [255; 3],
            tint,
            (0.26 / (1. - level).max(0.01)).min(0.72),
        ))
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
    // 对比不足先调整墨色，而不是给正文再铺一层底。强调色按钮的原色不受影响。
    let transmission = 1. - prefs.opacity;
    p.secondary_weight = 0.765 + 0.11 * transmission;
    p.muted = p.panel.lerp_to_gamma(
        p.text,
        if dark {
            0.83 + 0.065 * transmission
        } else {
            0.79 + 0.10 * transmission
        },
    );
    p.primary = color(prefs.accent);
    p.accent = accent;
    p.faint = p
        .panel
        .lerp_to_gamma(accent, if dark { 0.13 } else { 0.07 });
    p.soft = p
        .panel
        .lerp_to_gamma(accent, if dark { 0.23 } else { 0.14 });
    p.bg = p.panel.lerp_to_gamma(accent, 0.036);
    p.border = p.text.gamma_multiply(if dark { 0.17 } else { 0.13 });
    p.good = if dark {
        color([140, 228, 251])
    } else {
        color([19, 97, 151])
    };
    // 未就绪点也要与表面分开。状态名称留在提示中，不靠红绿区分语义。
    p.idle_dot = p.muted.lerp_to_gamma(p.panel, 0.08);
    p.live_dot = p.good;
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
        if std::thread::Builder::new()
            .name("外观渐变".into())
            .spawn(move || {
                let _ = tx.send((dark, gradient(&ctx, dark)));
                ctx.request_repaint();
            })
            .is_ok()
        {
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
        let image = photo
            .as_ref()
            .or_else(|| self.gradient.as_ref().map(|(_, t)| t));
        let screen = ctx.content_rect();
        let palette = palette_for(prefs, dark);
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(screen, 0., palette.bg);
        let state = Skin {
            prefs,
            dark,
            screen,
            crop: image.map_or(Rect::ZERO, |t| {
                crop(t.sharp.size_vec2(), screen.size(), prefs)
            }),
            layers: image.map(|t| (t.sharp.id(), t.blurred.id())),
            lift: image.map(|t| t.lift.id()),
            exposure: legibility::Exposure::new(
                image.and_then(|t| t.contrast.as_deref()),
                prefs,
                dark,
                image.map_or(0.5, |t| t.luminance),
            ),
            luminance: image.map_or(0.5, |t| t.luminance * prefs.brightness),
            feather: ctx.pixels_per_point().recip(),
            palette,
        };
        ctx.data_mut(|d| d.insert_temp(key(), state));
        if prior.is_none_or(|s| {
            s.dark != dark
                || s.prefs.tint != prefs.tint
                || s.prefs.accent != prefs.accent
                || s.prefs.opacity != prefs.opacity
                || s.prefs.radius != prefs.radius
        }) {
            theme::set_style(ctx, dark);
        }
        if let Some((sharp, _)) = state.layers {
            painter.add(state.image(&Outline::new(screen, 0.), state.crop, sharp, 1.));
            if prefs.wallpaper != WallpaperSource::None || prefs.brightness < 0.75 {
                painter.add(state.ambient(image.and_then(|t| t.lights.as_deref())));
            }
        }
    }
}

fn local_light(lights: &LightMap, uv: Pos2) -> f32 {
    let x = uv.x.clamp(0., 1.) * (GRID_X - 1) as f32;
    let y = uv.y.clamp(0., 1.) * (GRID_Y - 1) as f32;
    let (ix, iy) = (x as usize, y as usize);
    let row = |j: usize| {
        let value = |i| lights[j * GRID_X + i] as f32;
        egui::lerp(value(ix)..=value((ix + 1).min(GRID_X - 1)), x.fract())
    };
    egui::lerp(row(iy)..=row((iy + 1).min(GRID_Y - 1)), y.fract()) / 255.
}

// 清晰层模拟未散射的直达光。低于半个 8 位色阶时不再绘制，避免残留清晰轮廓。
fn sharp_weight(blur: f32) -> f32 {
    let weight = (1. - blur).powi(6);
    if weight < 0.5 / 255. { 0. } else { weight }
}

impl Skin {
    fn ambient_ink(self) -> Color32 {
        if self.dark {
            color([17, 22, 50])
        } else {
            color([244, 246, 255])
        }
    }

    fn ambient_weight(self, at: Vec2, lum: f32) -> f32 {
        // 只补偿背景亮度与主题的反差。用缓慢的二维偏光代替分割画面的横向明暗带。
        let mismatch = if self.dark { lum } else { 1. - lum };
        let t = ((mismatch - 0.21) / 0.58).clamp(0., 1.);
        let glare = t * t * (3. - 2. * t);
        let distance = (at * vec2(0.91, 0.42)).length_sq().min(1.);
        let falloff = 1. - distance * (2. - distance);
        let (outer, inner) = if self.dark {
            (0.36, 0.72)
        } else {
            (0.32, 0.73)
        };
        glare * egui::lerp(outer..=inner, falloff)
    }
    fn ambient(self, lights: Option<&LightMap>) -> Shape {
        let mut mesh = egui::Mesh::default();
        let ink = self.ambient_ink();
        mesh.vertices.reserve(GRID_X * GRID_Y);
        mesh.indices.reserve((GRID_X - 1) * (GRID_Y - 1) * 6);
        for y in 0..GRID_Y {
            for x in 0..GRID_X {
                let at = vec2(
                    x as f32 / (GRID_X - 1) as f32,
                    y as f32 / (GRID_Y - 1) as f32,
                );
                let uv = self.crop.min + at * self.crop.size();
                let lum = lights.map_or(self.luminance, |map| {
                    legibility::expose(local_light(map, uv), self.prefs.brightness)
                });
                let alpha = self.ambient_weight(at, lum);
                mesh.colored_vertex(
                    self.screen.min + at * self.screen.size(),
                    ink.gamma_multiply(alpha),
                );
                if x > 0 && y > 0 {
                    let d = (y * GRID_X + x) as u32;
                    let b = d - GRID_X as u32;
                    mesh.add_triangle(b - 1, b, d - 1);
                    mesh.add_triangle(d - 1, b, d);
                }
            }
        }
        Shape::mesh(mesh)
    }

    fn image(self, curve: &Outline, uv: Rect, id: TextureId, alpha: f32) -> Shape {
        let image = |c| curve.texture(id, uv, c, self.feather);
        let brightness = self.prefs.brightness;
        let normal = image(
            Color32::from_gray((brightness.min(1.) * 255.).round() as u8).gamma_multiply(alpha),
        );
        if brightness <= 1. {
            normal
        } else {
            let extra = ((brightness - 1.) * 255. * alpha).round() as u8;
            let increase = curve.texture(
                self.lift.unwrap_or(id),
                uv,
                Color32::from_rgb_additive(extra, extra, extra),
                self.feather,
            );
            Shape::Vec(vec![normal, increase])
        }
    }

    fn projection(self, rect: Rect) -> Rect {
        let project = |at: Pos2| {
            self.crop.min + (at - self.screen.min) / self.screen.size() * self.crop.size()
        };
        Rect::from_min_max(project(rect.min), project(rect.max))
    }
    fn scatter(self, uv: Rect, curve: &Outline, out: &mut Vec<Shape>) {
        let Some((sharp, blurred)) = self.layers else {
            return;
        };
        // 各块材质在自己的轮廓内取样，不带入其它控件的文字或保护光。
        out.push(curve.paint(self.palette.bg, Stroke::NONE));
        let direct = sharp_weight(self.prefs.blur);
        if direct > 0. {
            out.push(self.image(curve, uv, sharp, 1.));
        }
        if direct < 1. {
            out.push(self.image(curve, uv, blurred, 1. - direct));
        }
        // 高强度继续扩大散射范围。只对已有的低分辨率模糊纹理取样，不重做解码或 CPU 滤镜。
        let spread = (self.prefs.blur - 0.68).max(0.) * 0.16;
        if spread > 0.001 {
            let scale = self.crop.size() / self.screen.size()
                * self.screen.height().min(self.screen.width());
            for (i, dir) in [Vec2::X, -Vec2::X, Vec2::Y, -Vec2::Y]
                .into_iter()
                .enumerate()
            {
                // 顺序混合后中心占 40%，四个方向各占 15%。
                let alpha = 0.15 / (0.55 + i as f32 * 0.15);
                out.push(self.image(curve, uv.translate(dir * scale * spread), blurred, alpha));
            }
        }
    }

    fn surface(self, rect: Rect, radius: f32, role: Role, edge: Stroke) -> Shape {
        if !rect.is_positive() || !rect.is_finite() {
            return Shape::Noop;
        }
        let rect = if radius < 0.5 {
            // 对整个材质只取整一次，确保四条直边在任意缩放比例下都同相。
            let snap = |p: Pos2| ((p.to_vec2() / self.feather).round() * self.feather).to_pos2();
            Rect::from_min_max(snap(rect.min), snap(rect.max))
        } else {
            rect
        };
        let mut shapes = Vec::with_capacity(6);
        if role == Role::Rail {
            let shadow = egui::Shadow {
                offset: [0, 2],
                blur: 11,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(23, 26, 68, if self.dark { 28 } else { 15 }),
            };
            shapes.push(Shape::Rect(shadow.as_shape(rect, radius * 0.84)));
        }
        let curve = Outline::new(rect, radius);
        let uv = self.projection(rect);
        self.scatter(uv, &curve, &mut shapes);
        // 透明度只调节染色层。夜间保留冷色反光，说明区用连续底衬保证跨图明暗对比。
        let opacity = match role {
            Role::Card => self.prefs.opacity,
            Role::Rail => self.prefs.opacity * (0.32 + 0.68 * self.prefs.opacity),
            Role::Summary => self.prefs.opacity * (0.6 + 0.4 * self.prefs.opacity),
            Role::Note => self.prefs.opacity.max(if self.dark { 0.74 } else { 0.69 }),
            Role::Floating => self.prefs.opacity.max(0.84),
        };
        if opacity < 1. {
            let profile = self.exposure.profile(uv);
            let backing = if self.dark {
                color([8, 15, 40])
            } else {
                color([247, 248, 255])
            };
            shapes.push(curve.coating(|at| {
                backing.gamma_multiply(profile.protection(self.exposure, at, opacity))
            }));
        }
        let base = if self.dark && role != Role::Floating {
            let cast = match role {
                Role::Card if edge.color == self.palette.accent => 0.16,
                Role::Card => 0.035,
                Role::Rail => 0.08,
                Role::Summary => 0.025,
                _ => 0.,
            };
            self.palette
                .panel
                .lerp_to_gamma(color(mix(self.prefs.tint, [85, 103, 204], 0.76)), cast)
        } else {
            self.palette.panel
        };
        let footprint = rect.area() / self.screen.area().max(1.);
        let relief = if self.dark && role == Role::Card {
            let t = ((footprint - 0.06) / 0.14).clamp(0., 1.);
            t * t * (3. - 2. * t)
        } else {
            0.
        };
        if relief > 0. && opacity > 0. && opacity < 1. {
            // 大面板的迎光边透出少量环境色，正文中心仍用用户选定的染色与保护光。
            // 两个透明度端点保持不变，表面处理不改变面板尺寸和裁切。
            shapes.push(curve.coating(|at| {
                let edge = (at - Vec2::splat(0.5)).abs().max_elem() * 2.;
                let transmission = relief * (1. - opacity) * edge * (0.14 + 0.21 * (1. - at.y));
                base.gamma_multiply(opacity * (1. - transmission))
            }));
        } else {
            shapes.push(curve.paint(base.gamma_multiply(opacity), Stroke::NONE));
        }
        // 反射随表面方向和透光率变化；全透及完全不透明时都回到用户设定。
        let reflection = 4. * opacity * (1. - opacity);
        if reflection > 0. {
            let cool = if self.dark {
                Color32::from_rgba_unmultiplied(138, 176, 255, (49. - 17. * relief) as u8)
            } else {
                Color32::from_white_alpha(80)
            };
            let warm = if self.dark {
                Color32::from_rgba_unmultiplied(181, 145, 252, 28)
            } else {
                Color32::from_rgba_unmultiplied(178, 188, 248, 28)
            };
            shapes.push(curve.coating(|at| {
                let slope = at.x * 0.67 + at.y * 0.33;
                cool.lerp_to_gamma(warm, slope)
                    .gamma_multiply(reflection * (0.06 + 0.94 * (slope * 2. - 1.).powi(2)))
            }));
        }
        if !edge.is_empty() && edge.color != self.palette.border {
            shapes.push(curve.paint(Color32::TRANSPARENT, edge));
        } else {
            let raised = matches!(role, Role::Rail | Role::Floating);
            let (lit, shade) = if self.dark {
                (
                    Color32::from_white_alpha(if raised { 112 } else { 52 }),
                    Color32::from_rgba_unmultiplied(163, 180, 228, if raised { 67 } else { 15 }),
                )
            } else {
                (
                    Color32::from_white_alpha(if raised { 236 } else { 173 }),
                    Color32::from_rgba_unmultiplied(90, 102, 154, if raised { 62 } else { 54 }),
                )
            };
            shapes.push(curve.rim(lit, shade, self.feather));
        }
        Shape::Vec(shapes)
    }
}

pub(in crate::ui) fn plate(ui: &Ui, rect: Rect, radius: f32) {
    if let Some(s) = skin(ui.ctx()) {
        ui.painter().add(s.plate(rect, radius));
    }
}

// 在 egui 最终裁切前替换面板底色和常规控件轮廓。不改变点击区域、文字与滚动范围。
pub(in crate::ui) fn finish_frame(ctx: &egui::Context) {
    let state = skin(ctx);
    let ids = ctx.memory(|m| {
        m.layer_ids()
            .filter(|id| state.is_some() || id.order == egui::Order::Tooltip)
            .collect::<Vec<_>>()
    });
    if ids.is_empty() {
        return;
    }
    let tooltip_fill = ctx.style().visuals.window_fill().to_opaque();
    ctx.graphics_mut(|layers| {
        for id in ids {
            let Some(list) = layers.get_mut(id) else {
                continue;
            };
            let floating = id.order != egui::Order::Background;
            let count = list.all_entries().len();
            if id.order == egui::Order::Tooltip {
                // egui 的 Area 同时淡入文字和底板。先让底板完整遮挡原内容，
                // 字形与阴影仍按 egui 的原时序淡入，不修改经典主题或全局动画。
                for i in 0..count {
                    let mut covered = false;
                    list.mutate_shape(egui::layers::ShapeIdx(i), |entry| {
                        covered = cover_tooltip(&mut entry.shape, tooltip_fill, state);
                    });
                    if covered {
                        break;
                    }
                }
                continue;
            }
            let Some(state) = state else { continue };
            for i in 0..count {
                list.mutate_shape(egui::layers::ShapeIdx(i), |entry| {
                    frost(&mut entry.shape, state, floating, entry.clip_rect);
                });
            }
        }
    });
}

fn cover_tooltip(shape: &mut Shape, fill: Color32, state: Option<Skin>) -> bool {
    match shape {
        Shape::Vec(parts) => parts
            .iter_mut()
            .any(|part| cover_tooltip(part, fill, state)),
        Shape::Rect(r) if r.brush.is_none() && r.blur_width == 0. && r.rect.is_positive() => {
            if let Some(skin) = state {
                let radius = (r.corner_radius.nw as f32).min(r.rect.height() * 0.48);
                let edge = Stroke::new(0.85_f32, skin.palette.border);
                *shape = Outline::new(r.rect, radius).paint(fill, edge);
            } else {
                r.fill = fill;
            }
            true
        }
        _ => false,
    }
}

fn frost(shape: &mut Shape, state: Skin, floating: bool, clip: Rect) {
    match shape {
        Shape::Vec(shapes) => {
            for part in shapes {
                frost(part, state, floating, clip);
            }
        }
        Shape::Rect(r) if state.is_card(r) && clip.intersects(r.rect) => {
            let (radius, role) = if floating {
                (state.outer_radius(), Role::Floating)
            } else {
                (state.radius(), Role::Card)
            };
            *shape = state.surface(r.rect, radius, role, r.stroke);
        }
        Shape::Rect(r)
            if r.brush.is_none()
                && r.blur_width == 0.
                && r.corner_radius != CornerRadius::ZERO
                && r.rect.height() >= 16.
                && r.rect.width() >= 21.
                && r.rect.size() != vec2(36., 20.)
                && clip.intersects(r.rect) =>
        {
            // 开关、圆点和图标字形保持本身的几何意义。嵌套控件比父容器更收敛。
            let radius = if r.rect.height() > 42. {
                state.radius() * 0.74
            } else if r.rect.height() <= 25. {
                state.control_radius() * 0.72
            } else {
                state.control_radius()
            };
            *shape = Outline::new(r.rect, radius).paint(r.fill, r.stroke);
        }
        _ => {}
    }
}
