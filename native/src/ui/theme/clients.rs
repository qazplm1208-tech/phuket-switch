//! 这组小标记直接绘制成矢量，随显示器缩放；不访问图标服务，也不创建额外贴图。
use super::*;
use egui::epaint::{Mesh, Vertex, WHITE_UV};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

struct Mark<'a> {
    painter: &'a egui::Painter,
    center: Pos2,
    unit: f32,
    dark: bool,
}

impl Mark<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.center + vec2(x - 12., y - 12.) * self.unit
    }

    fn ink(&self, day: u32, night: u32) -> Color32 {
        rgb(if self.dark { night } else { day })
    }

    fn line(&self, path: &[(f32, f32)], width: f32, color: Color32) {
        let points: Vec<_> = path.iter().map(|&(x, y)| self.at(x, y)).collect();
        let weight = (width * self.unit).max(0.95);
        for endpoint in [points[0], points[points.len() - 1]] {
            self.painter.circle_filled(endpoint, weight * 0.5, color);
        }
        self.painter
            .add(egui::Shape::line(points, Stroke::new(weight, color)));
    }

    fn claude(&self) {
        let orange = self.ink(0xd9673f, 0xff936c);
        self.painter
            .circle_filled(self.center, 3.1 * self.unit, orange);
        for (i, r) in [
            10., 11., 10.6, 9.9, 11.2, 10.1, 11., 10.8, 9.8, 11.3, 10.8, 10.4,
        ]
        .into_iter()
        .enumerate()
        {
            let angle = i as f32 * TAU / 12. - 0.08;
            let dir = Vec2::angled(angle);
            let normal = dir.rot90();
            let base = self.center + dir * (1.3 * self.unit);
            let tip = self.center + dir * (r * self.unit) + normal * (0.3 * self.unit);
            let w = normal * self.unit;
            self.painter.add(egui::Shape::convex_polygon(
                vec![
                    base - w * 1.05,
                    tip - w * 0.93,
                    tip + w * 0.78,
                    base + w * 1.05,
                ],
                orange,
                Stroke::NONE,
            ));
        }
    }

    fn codex(&self) {
        let rect = Rect::from_center_size(self.center, vec2(21.8, 19.6) * self.unit);
        self.painter
            .rect_filled(rect, 5.9 * self.unit, self.ink(0x2866de, 0x5689f5));
        self.line(
            &[(6.2, 8.3), (10.1, 12.), (6.2, 15.7)],
            1.95,
            Color32::WHITE,
        );
        self.line(&[(12.8, 15.5), (17.9, 15.5)], 1.95, Color32::WHITE);
    }

    // 六瓣共用同一条折线和相切圆弧，内圈在小尺寸下也留得出完整的六边形。
    fn gpt(&self) {
        let ink = self.ink(0x262b36, 0xe4e9f5);
        let stroke = Stroke::new((1.51 * self.unit).max(1.05), ink);
        let inset = 2.66_f32;
        let offset = inset * 3_f32.sqrt();
        for k in 0..6 {
            let a = k as f32 * PI / 3. - FRAC_PI_2;
            let x = Vec2::angled(a);
            let y = Vec2::angled(a + FRAC_PI_2);
            let at = |u: f32, v: f32| self.center + (x * u + y * v) * self.unit;
            let mut path = Vec::with_capacity(20);
            path.push(at(inset, -offset / 3.));
            for i in 0..=18 {
                let theta = PI * i as f32 / 18.;
                path.push(at(
                    inset * (2. * theta.cos() - 1.),
                    offset + 2. * inset * theta.sin(),
                ));
            }
            self.painter.add(egui::Shape::line(path, stroke));
        }
    }

    fn gemini(&self) {
        let colors = if self.dark {
            [0xf7a0b1, 0xbb9afa, 0x71b4ff, 0xa48aff]
        } else {
            [0xe87993, 0x9859e1, 0x308bfd, 0x6477ed]
        };
        let mut mesh = Mesh::default();
        mesh.vertices.push(Vertex {
            pos: self.center,
            uv: WHITE_UV,
            color: self.ink(0x656ee6, 0x9a98ff),
        });
        for i in 0..48 {
            let q = i / 12;
            let a = q as f32 * FRAC_PI_2 - FRAC_PI_2;
            let t = (i % 12) as f32 / 12.;
            let delta =
                Vec2::angled(a) * (1. - t).powi(2) + Vec2::angled(a + FRAC_PI_2) * t.powi(2);
            let pos = self.center + delta * (11.9 * self.unit);
            mesh.vertices.push(Vertex {
                pos,
                uv: WHITE_UV,
                color: rgb(colors[q]).lerp_to_gamma(rgb(colors[(q + 1) % 4]), t),
            });
            mesh.add_triangle(0, 1 + i as u32, 1 + (i as u32 + 1) % 48);
        }
        self.painter.add(mesh);
    }

    fn orbit(&self) {
        let blue = self.ink(0x406ade, 0x689afe);
        let coral = self.ink(0xe65a49, 0xff8777);
        let gold = self.ink(0xed9c18, 0xffc257);
        self.line(&[(2.4, 18.6), (5.6, 15.7), (8.4, 10.9)], 3.3, blue);
        self.line(
            &[
                (8.4, 10.9),
                (10.5, 6.2),
                (12., 5.3),
                (13.5, 6.2),
                (15.6, 10.9),
            ],
            3.3,
            coral,
        );
        self.line(&[(15.6, 10.9), (18.4, 15.7), (21.6, 18.6)], 3.3, gold);
        self.painter.circle_filled(
            self.at(12., 16.4),
            2.05 * self.unit,
            self.ink(0x268f9f, 0x66d0df),
        );
    }

    fn deepseek(&self) {
        let blue = self.ink(0x406ded, 0x769dff);
        let body = |xy: &[(f32, f32)]| {
            self.painter.add(egui::Shape::convex_polygon(
                xy.iter().map(|&(x, y)| self.at(x, y)).collect(),
                blue,
                Stroke::NONE,
            ))
        };
        body(&[
            (1.0, 10.),
            (3.2, 7.7),
            (6., 7.),
            (8.5, 7.6),
            (12.2, 10.8),
            (17.6, 14.),
            (17.4, 17.8),
            (14.7, 19.4),
            (10.5, 19.6),
            (6.5, 18.2),
            (3.2, 15.3),
        ]);
        body(&[
            (12.2, 12.),
            (16., 11.2),
            (18.1, 9.6),
            (19.8, 9.9),
            (20., 13.2),
            (17.1, 17.9),
            (13.4, 18.1),
        ]);
        body(&[
            (18.3, 11.),
            (16., 8.3),
            (15.7, 5.5),
            (18.6, 6.4),
            (20., 8.5),
        ]);
        body(&[
            (18.6, 9.),
            (21.1, 6.5),
            (23.5, 6.2),
            (22.9, 9.),
            (19.3, 10.9),
        ]);
        self.painter
            .circle_filled(self.at(5.4, 10.6), 0.9 * self.unit, Color32::WHITE);
        self.line(
            &[(9.5, 11.6), (12.1, 14.), (14.4, 15.2)],
            1.07,
            Color32::from_white_alpha(231),
        );
    }
}

pub(in crate::ui) fn client_mark(ui: &Ui, center: Pos2, size: f32, client: &str) {
    let m = Mark {
        painter: ui.painter(),
        center,
        unit: size / 24.,
        dark: ui.visuals().dark_mode,
    };
    match client {
        "claude" | "claude-desktop" => m.claude(),
        "codex" => m.codex(),
        "gpt-native" => m.gpt(),
        "gemini" => m.gemini(),
        "antigravity" => m.orbit(),
        "deepseek-harness" => m.deepseek(),
        _ => draw_icon(ui, center, size, Icon::Boxes, palette(ui).secondary()),
    }
}
