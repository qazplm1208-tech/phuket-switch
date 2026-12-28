//! 将壁纸的局部动态范围压缩成低分辨率光度表。玻璃取样只发生在各自的连续
//! 轮廓内，不读文字、不从字形向外投光，也不铺设跨越卡片间隙的保护层。
use super::*;

const COLS: usize = 12;
const ROWS: usize = 8;
const CELLS: usize = COLS * ROWS;

#[derive(Clone, Copy)]
struct Band {
    low: f32,
    high: f32,
    scattered: f32,
}

pub(super) struct Samples(Box<[Band]>);

impl Samples {
    pub(super) fn read(source: &Wallpaper) -> Self {
        let mut ranges = Vec::with_capacity(CELLS);
        for cell in 0..CELLS {
            let mut values = [0u8; 144];
            let mut blurred = 0.;
            for (i, value) in values.iter_mut().enumerate() {
                let u = (cell % COLS * 12 + i % 12) as f32 + 0.5;
                let v = (cell / COLS * 12 + i / 12) as f32 + 0.5;
                let sample = |image: &image::RgbaImage| {
                    let x = u * image.width() as f32 / (COLS * 12) as f32;
                    let y = v * image.height() as f32 / (ROWS * 12) as f32;
                    let [r, g, b, a] = image.get_pixel(x as u32, y as u32).0;
                    let intensity = color([r, g, b]).intensity();
                    egui::lerp(0.5..=intensity, a as f32 / 255.)
                };
                *value = (sample(&source.sharp) * 255.).round() as u8;
                blurred += sample(&source.blurred);
            }
            // 使用两端的分位数，避免少数孤立的噪点决定一整片底色。
            values.sort_unstable();
            ranges.push(Band {
                low: values[7] as f32 / 255.,
                high: values[136] as f32 / 255.,
                scattered: blurred / values.len() as f32,
            });
        }
        Self(ranges.into_boxed_slice())
    }
}

// 只传递光度，不复制图像；亮度、模糊和明暗模式改变时仅重算这一小张表。
#[derive(Clone, Copy)]
pub(super) struct Exposure([u8; CELLS]);

impl Exposure {
    pub(super) fn new(samples: Option<&Samples>, prefs: GlassPrefs, dark: bool, mean: f32) -> Self {
        let sharp = sharp_weight(prefs.blur);
        let cells = std::array::from_fn(|i| {
            let lum = if let Some(samples) = samples {
                let band = samples.0[i];
                let bound = if dark { band.high } else { band.low };
                egui::lerp(band.scattered..=bound, sharp)
            } else {
                mean
            };
            let lum = expose(lum, prefs.brightness);
            let mismatch = if dark { lum } else { 1. - lum };
            // 明暗相合时不补底。反差越大越接近可读阈值，但不压成不透明色板。
            let min_contrast = if dark { 0.35 } else { 0.29 };
            let need = ((mismatch - min_contrast) / (mismatch - 0.055).max(0.01)).clamp(0., 0.70);
            (need * 255.).round() as u8
        });
        Self(cells)
    }

    pub(super) fn demand(self, uv: Pos2) -> f32 {
        let x = (uv.x * COLS as f32 - 0.5).clamp(0., (COLS - 1) as f32);
        let y = (uv.y * ROWS as f32 - 0.5).clamp(0., (ROWS - 1) as f32);
        let (ix, iy) = (x as usize, y as usize);
        let row = |j: usize| {
            let get = |i: usize| self.0[j * COLS + i] as f32;
            egui::lerp(get(ix)..=get((ix + 1).min(COLS - 1)), x.fract())
        };
        egui::lerp(row(iy)..=row((iy + 1).min(ROWS - 1)), y.fract()) / 255.
    }

    pub(super) fn profile(self, uv: Rect) -> Profile {
        let mut mean = 0.;
        let mut peak = 0.0_f32;
        for y in 0..4 {
            for x in 0..6 {
                let point = uv.min + uv.size() * vec2((x as f32 + 0.5) / 6., (y as f32 + 0.5) / 4.);
                let strength = self.demand(point);
                mean += strength;
                peak = peak.max(strength);
            }
        }
        Profile {
            peak,
            mean: mean / 24.,
            bounds: uv,
        }
    }
}

// 提亮端采用逐通道的高光滚降。白点保持白，暗端保持黑，不把浅色纹理截成大片纯白。
pub(super) fn expose(value: f32, brightness: f32) -> f32 {
    if brightness <= 1. {
        value * brightness
    } else {
        value + (brightness - 1.) * value * (1. - value) * 2.
    }
}

pub(super) struct Profile {
    peak: f32,
    mean: f32,
    bounds: Rect,
}

impl Profile {
    // 用同一表面的主色和高反差部分作为公共基准，只让光线在材质内缓慢变化。
    pub(super) fn protection(&self, exposure: Exposure, at: Vec2, opacity: f32) -> f32 {
        let local = exposure.demand(self.bounds.min + at * self.bounds.size());
        let shared = egui::lerp(self.mean..=self.peak, 0.84);
        let need = egui::lerp(shared..=local, 0.13);
        transmittance_guard(need, opacity)
    }
}

fn transmittance_guard(need: f32, opacity: f32) -> f32 {
    // 总透射率单调，染色本身已经能承担的部分不重复叠加到底衬上。
    let trans = 1. - opacity;
    if need <= 0. || trans <= 0. {
        return 0.;
    }
    (1. - (1. - need) / trans.powf(1.1 * need)).clamp(0., 0.70)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_and_exposure_remain_continuous_and_monotone() {
        for need in [0., 0.12, 0.37, 0.65, 0.70] {
            let mut last = -1.;
            for pct in 0..=100 {
                let t = pct as f32 / 100.;
                let effective = t * (1. - transmittance_guard(need, 1. - t));
                assert!(effective > last && effective <= t);
                last = effective;
            }
            assert!(last >= 0.299);
        }
        for step in 0..=150 {
            let b = step as f32 / 100.;
            assert!(expose(0.35, b) <= expose(0.8, b));
            assert!(expose(0.95, b) <= 1.);
            if b > 0. {
                assert!(expose(0.42, b) > expose(0.42, b - 0.01));
            }
        }
    }
}
