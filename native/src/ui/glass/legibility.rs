//! 只在高透明、低模糊且文字与其下壁纸对比不足时补局部底光。
//! 亮度摘要跟随贴图生命周期，既不保存文字，也不下载或持久化额外图片。
use super::*;

const COLS: usize = 112;
const ROWS: usize = 72;
const SIZE: usize = COLS * ROWS;

pub(super) struct Samples(Box<[[u8; 2]]>);

impl Samples {
    pub(super) fn read(image: &image::RgbaImage) -> Self {
        // 每格取 3×3 个样点，保留局部亮度范围而非整图均值。
        let mut values = vec![[255, 0]; SIZE].into_boxed_slice();
        for (index, band) in values.iter_mut().enumerate() {
            for oy in [1, 3, 5] {
                for ox in [1, 3, 5] {
                    let x = (index % COLS * 6 + ox) * image.width() as usize / (COLS * 6);
                    let y = (index / COLS * 6 + oy) * image.height() as usize / (ROWS * 6);
                    let [r, g, b, a] = image.get_pixel(x as u32, y as u32).0;
                    if a > 64 {
                        let grey = ((54 * r as u32 + 183 * g as u32 + 19 * b as u32) / 256) as u8;
                        band[0] = band[0].min(grey);
                        band[1] = band[1].max(grey);
                    }
                }
            }
        }
        Self(values)
    }

    fn range(&self, state: Skin, region: Rect) -> f32 {
        let at = |p: Pos2| {
            let uv =
                state.crop.min + (p - state.screen.min) / state.screen.size() * state.crop.size();
            let col = ((uv.x * COLS as f32) as usize).min(COLS - 1);
            let row = ((uv.y * ROWS as f32) as usize).min(ROWS - 1);
            (col, row)
        };
        let (x1, y1) = at(region.min);
        let (x2, y2) = at(region.max);
        let mut level = if state.dark { 0 } else { 255 };
        for y in y1..=y2 {
            for x in x1..=x2 {
                let [lo, hi] = self.0[y * COLS + x];
                level = if state.dark {
                    level.max(hi)
                } else {
                    level.min(lo)
                };
            }
        }
        let raw = (level as f32 * state.prefs.brightness / 255.).min(1.);
        egui::lerp(raw..=state.palette.panel.intensity(), state.prefs.opacity)
    }

    pub(super) fn shade(&self, shape: &mut Shape, state: Skin, clip: Rect, controls: &[Rect]) {
        let Shape::Text(t) = shape else { return };
        let rect = t.visual_bounding_rect().intersect(clip);
        if !rect.is_positive() || controls.iter().rev().any(|r| r.contains(rect.center())) {
            return;
        }
        let ink = t
            .override_text_color
            .or_else(|| {
                t.galley
                    .job
                    .sections
                    .first()
                    .map(|s| s.format.color)
                    .filter(|c| *c != Color32::PLACEHOLDER)
            })
            .unwrap_or(t.fallback_color);
        if ink.a() < 180 || state.dark != (ink.intensity() > 0.51) {
            return;
        }
        let target = target_grey(ink, state.dark);
        let fade = (1. - state.prefs.opacity / 0.55).clamp(0., 1.)
            * (1. - state.prefs.blur / 0.58).clamp(0., 1.);
        let n = ((rect.width() / 16.).ceil() as usize).clamp(1, 96);
        let step = rect.width() / n as f32;
        let mut weights = Vec::with_capacity(n + 2);
        weights.push(0.);
        for i in 0..n {
            let cell = Rect::from_min_size(
                rect.min + vec2(step * i as f32, 0.),
                vec2(step, rect.height()),
            );
            let grey = self.range(state, cell);
            let deficit = if state.dark {
                (grey - target) / grey.max(0.01)
            } else {
                (target - grey) / (1. - grey).max(0.01)
            };
            weights.push(deficit.clamp(0., 0.91) * fade);
        }
        if weights.iter().all(|&a| a < 0.02) {
            return;
        }
        weights.push(0.);
        // 连续淡出至字形边界外，避免整卡抬亮、逐行胶囊和生硬描边。
        let shade = if state.dark {
            Color32::from_rgb(8, 12, 32)
        } else {
            Color32::WHITE
        };
        let mut mesh = egui::Mesh::default();
        let rows = [
            rect.top() - 8.,
            rect.top() - 2.,
            rect.bottom() + 3.,
            rect.bottom() + 9.,
        ];
        for col in 0..=n + 2 {
            let (x, alpha) = if col == 0 {
                (rect.left() - 9., 0.)
            } else if col == n + 2 {
                (rect.right() + 9., 0.)
            } else {
                (
                    rect.left() + (col - 1) as f32 * step,
                    weights[col - 1].max(weights[col]),
                )
            };
            for (row, &y) in rows.iter().enumerate() {
                let value = if row == 0 || row == 3 { 0. } else { alpha };
                mesh.colored_vertex(pos2(x, y), shade.gamma_multiply(value));
                if col > 0 && row > 0 {
                    let j = (col * 4 + row) as u32;
                    mesh.add_triangle(j - 5, j - 1, j - 4);
                    mesh.add_triangle(j - 4, j - 1, j);
                }
            }
        }
        let original = std::mem::replace(shape, Shape::Noop);
        *shape = Shape::Vec(vec![Shape::mesh(mesh), original]);
    }
}

// 把当前字色所需的邻底亮度换回伽马空间，以便在绘制时估算补光量。
fn target_grey(ink: Color32, dark: bool) -> f32 {
    let linear = |c: u8| {
        let c = c as f32 / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let y = 0.2126 * linear(ink.r()) + 0.7152 * linear(ink.g()) + 0.0722 * linear(ink.b());
    let target = if dark {
        (y + 0.05) / 5. - 0.05
    } else {
        (y + 0.05) * 5. - 0.05
    };
    (1.055 * target.clamp(0., 1.).powf(1. / 2.4) - 0.055).clamp(0., 1.)
}
