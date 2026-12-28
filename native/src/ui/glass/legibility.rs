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
}

// 所有可见文字共享一张低分辨率光场。只存位置和明暗需求，不按字形画矩形。
// 相邻信息共用平缓的保护区，采用最大需求而非层层叠加，以免密集处过暗。
pub(super) struct Field<'a> {
    state: Skin,
    samples: &'a Samples,
    lights: &'a LightMap,
    pitch: Vec2,
    cols: usize,
    rows: usize,
    weights: Vec<f32>,
    zones: Vec<Zone>,
}

struct Zone {
    frame: Rect,
    content: Rect,
    unit: f32,
    demand: f32,
}

impl<'a> Field<'a> {
    pub(super) fn new(state: Skin, samples: &'a Samples, lights: &'a LightMap) -> Self {
        let cols = (state.screen.width() / 10.).ceil().clamp(8., 196.) as usize + 1;
        let rows = (state.screen.height() / 10.).ceil().clamp(8., 156.) as usize + 1;
        Self {
            state,
            samples,
            lights,
            cols,
            rows,
            pitch: state.screen.size() / vec2((cols - 1) as f32, (rows - 1) as f32),
            weights: vec![0.; cols * rows],
            zones: Vec::new(),
        }
    }

    pub(super) fn collect(&mut self, shape: &Shape, clip: Rect, controls: &[Rect]) {
        if let Shape::Rect(r) = shape
            && self.state.is_card(r)
            && clip.intersects(r.rect)
        {
            self.zones.push(Zone {
                frame: r.rect,
                content: Rect::NOTHING,
                unit: 0.,
                demand: 0.,
            });
            return;
        }
        let Shape::Text(t) = shape else { return };
        let rect = t
            .visual_bounding_rect()
            .intersect(clip)
            .intersect(self.state.screen);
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
        if ink.a() < 180 || self.state.dark != (ink.intensity() > 0.51) {
            return;
        }
        let target = target_grey(ink, self.state.dark);
        let unit = rect.height().clamp(13., 22.);
        // 短卡片内的标题、图标、状态和几行附注按同一个内容区保护。
        // 不把远处无关的文字或大卡片两侧的空白连成一整块板。
        if let Some(i) = self
            .zones
            .iter()
            .rposition(|z| z.frame.contains(rect.center()))
            && self.zones[i].frame.height() <= 9. * unit
            && self.zones[i].frame.width() <= 30. * unit
        {
            let demand = self.demand(rect, target);
            let zone = &mut self.zones[i];
            zone.content = zone.content.union(rect);
            zone.unit = zone.unit.max(unit);
            zone.demand = zone.demand.max(demand);
            return;
        }
        let sections = (rect.width() / (unit * 3.5)).ceil().clamp(1., 64.) as usize;
        let step = rect.width() / sections as f32;
        for i in 0..sections {
            let cell = Rect::from_min_size(
                rect.min + vec2(step * i as f32, 0.),
                vec2(step, rect.height()),
            );
            let strength = self.demand(cell, target);
            if strength > 0.015 {
                self.merge(cell, unit, strength);
            }
        }
    }

    fn demand(&self, cell: Rect, target: f32) -> f32 {
        let state = self.state;
        let raw = self.samples.range(state, cell);
        let at = (cell.center() - state.screen.min) / state.screen.size();
        let uv = state.crop.min + at * state.crop.size();
        let local = local_light(self.lights, uv) * state.prefs.brightness;
        // 原有的环境光也在同一块底图上，先扣除它已经提供的对比，再补差额。
        let base = state.ambient_ink().intensity();
        let grey = egui::lerp(raw..=base, state.ambient_weight(at.x, local));
        let deficit = if state.dark {
            (grey - target) / (grey - 0.064).max(0.01)
        } else {
            (target - grey) / (1. - grey).max(0.01)
        };
        deficit.clamp(0., if state.dark { 0.47 } else { 0.70 })
    }

    fn merge(&mut self, area: Rect, unit: f32, strength: f32) {
        let core = area.expand2(vec2(1.3 * unit, 0.65 * unit));
        let spread = vec2(8.2 * unit, 5.3 * unit);
        let min = (core.min - self.state.screen.min - spread) / self.pitch;
        let max = (core.max - self.state.screen.min + spread) / self.pitch;
        for y in min.y as usize..=(max.y.ceil() as usize).min(self.rows - 1) {
            for x in min.x as usize..=(max.x.ceil() as usize).min(self.cols - 1) {
                let pos = self.state.screen.min + vec2(x as f32, y as f32) * self.pitch;
                let d = ((pos - core.clamp(pos)) / spread).length_sq().min(1.);
                // 中心和边缘的斜率都收至零；纵向留给同组上下行相连的范围。
                let falloff = (1. - d).powi(2);
                let value = &mut self.weights[y * self.cols + x];
                *value = value.max(strength * falloff);
            }
        }
    }

    pub(super) fn finish(mut self) -> Shape {
        for zone in std::mem::take(&mut self.zones) {
            if zone.demand > 0.015 && zone.content.is_positive() {
                self.merge(zone.content, zone.unit, zone.demand);
            }
        }
        if self.weights.iter().all(|&w| w < 0.01) {
            return Shape::Noop;
        }
        // 低通消除两团保护区相接时的细小折痕。固定网格上执行，不逐像素处理壁纸。
        let mut scratch = vec![0.; self.weights.len()];
        for stride in [1, self.cols] {
            for (i, out) in scratch.iter_mut().enumerate() {
                let first = if stride == 1 {
                    i % self.cols == 0
                } else {
                    i < self.cols
                };
                let last = if stride == 1 {
                    i % self.cols + 1 == self.cols
                } else {
                    i + stride >= self.weights.len()
                };
                let a = self.weights[if first { i } else { i - stride }];
                let b = self.weights[if last { i } else { i + stride }];
                *out = (a + self.weights[i] * 2. + b) * 0.25;
            }
            std::mem::swap(&mut self.weights, &mut scratch);
        }
        let ink = if self.state.dark {
            Color32::from_rgb(12, 17, 39)
        } else {
            Color32::WHITE
        };
        let mut mesh = egui::Mesh::default();
        mesh.vertices.reserve(self.weights.len());
        for (i, &value) in self.weights.iter().enumerate() {
            let x = i % self.cols;
            let y = i / self.cols;
            let pos = self.state.screen.min + vec2(x as f32, y as f32) * self.pitch;
            mesh.colored_vertex(pos, ink.gamma_multiply(value));
            if x > 0
                && y > 0
                && value
                    .max(self.weights[i - 1])
                    .max(self.weights[i - self.cols])
                    .max(self.weights[i - self.cols - 1])
                    >= 0.002
            {
                let k = i as u32;
                let j = k - self.cols as u32;
                mesh.add_triangle(j - 1, j, k - 1);
                mesh.add_triangle(k - 1, j, k);
            }
        }
        Shape::mesh(mesh)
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
