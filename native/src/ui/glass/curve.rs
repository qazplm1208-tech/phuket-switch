//! 连续圆角：直线与四分之一超椭圆相切。面板纹理、色层、轮廓共用一条曲线。
use super::*;
use egui::epaint::{Mesh, Shape, Vertex};
use std::sync::LazyLock;

// n > 2 时，圆角靠近水平/垂直边的曲率趋于零，不会突然从直线切到固定曲率的圆弧。
const N: f32 = 2.65;
const STEPS: usize = 12;
static QUARTER: LazyLock<[(Vec2, Vec2); STEPS + 1]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let angle = std::f32::consts::FRAC_PI_2 * i as f32 / STEPS as f32;
        let v = vec2(
            angle.sin().max(0.).powf(2. / N),
            angle.cos().max(0.).powf(2. / N),
        );
        let normal = vec2(v.x.powf(N - 1.), v.y.powf(N - 1.)).normalized();
        (v, normal)
    })
});

pub(super) struct Outline {
    rect: Rect,
    points: Vec<Pos2>,
    normals: Vec<Vec2>,
}

impl Outline {
    pub(super) fn new(rect: Rect, radius: f32) -> Self {
        let radius = radius
            .min(rect.width() * 0.49)
            .min(rect.height() * 0.49)
            .max(0.);
        if radius < 0.5 {
            return Self {
                rect,
                points: Vec::new(),
                normals: Vec::new(),
            };
        }
        let step = if radius < 7. {
            3
        } else if radius < 13. {
            2
        } else {
            1
        };
        let mut points = Vec::with_capacity(4 * (STEPS / step + 1));
        let mut normals = Vec::with_capacity(points.capacity());
        let inset = rect.shrink(radius);
        for (index, center) in [
            inset.right_top(),
            inset.right_bottom(),
            inset.left_bottom(),
            inset.left_top(),
        ]
        .into_iter()
        .enumerate()
        {
            let turn = |v: Vec2| match index {
                0 => vec2(v.x, -v.y),
                1 => vec2(v.y, v.x),
                2 => vec2(-v.x, v.y),
                _ => vec2(-v.y, -v.x),
            };
            for &(v, normal) in QUARTER.iter().step_by(step) {
                points.push(center + turn(v) * radius);
                normals.push(turn(normal));
            }
        }
        Self {
            rect,
            points,
            normals,
        }
    }

    pub(super) fn paint(&self, fill: Color32, stroke: Stroke) -> Shape {
        if self.points.is_empty() {
            return Shape::Rect(egui::epaint::RectShape::new(
                self.rect,
                0.,
                fill,
                stroke,
                egui::StrokeKind::Inside,
            ));
        }
        let path = if stroke.is_empty() {
            self.points.clone()
        } else {
            self.points
                .iter()
                .zip(&self.normals)
                .map(|(point, normal)| *point - *normal * (0.5 * stroke.width))
                .collect()
        };
        Shape::convex_polygon(path, fill, stroke)
    }

    pub(super) fn reflection(&self, light: Color32) -> Shape {
        if light.a() == 0 {
            return Shape::Noop;
        }
        let rect = self.rect;
        let corner = [
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ];
        let rim = if self.points.is_empty() {
            corner.as_slice()
        } else {
            &self.points
        };
        let mut mesh = Mesh::default();
        mesh.vertices.reserve(1 + rim.len());
        mesh.indices.reserve(3 * rim.len());
        mesh.colored_vertex(rect.center(), light.gamma_multiply(0.18));
        for (i, &point) in rim.iter().enumerate() {
            let uv = (point - rect.min) / rect.size();
            let weight = (1. - uv.x * 0.4 - uv.y * 0.6).clamp(0., 1.).powi(2);
            mesh.colored_vertex(point, light.gamma_multiply(weight));
            mesh.add_triangle(0, 1 + i as u32, 1 + ((i + 1) % rim.len()) as u32);
        }
        Shape::mesh(mesh)
    }

    // 顺轮廓法线投一条细的反射带。亮边和背光面共用顶点，不额外放大外框。
    pub(super) fn rim(&self, lit: Color32, shade: Color32, pixel: f32) -> Shape {
        if self.points.is_empty() {
            return self.paint(
                Color32::TRANSPARENT,
                Stroke::new(0.9_f32, shade.lerp_to_gamma(lit, 0.48)),
            );
        }
        let mut mesh = Mesh::default();
        let count = self.points.len() as u32;
        mesh.vertices.reserve(count as usize * 3);
        mesh.indices.reserve(count as usize * 12);
        let half_width = (pixel * 1.22).clamp(0.55, 1.);
        for (&at, &normal) in self.points.iter().zip(&self.normals) {
            let facing = (0.5 - normal.x * 0.26 - normal.y * 0.42).clamp(0., 1.);
            mesh.colored_vertex(at, Color32::TRANSPARENT);
            mesh.colored_vertex(at - normal * half_width, shade.lerp_to_gamma(lit, facing));
            mesh.colored_vertex(at - normal * half_width * 2., Color32::TRANSPARENT);
        }
        for i in 0..count {
            let a = 3 * i;
            let b = 3 * ((i + 1) % count);
            for k in [0, 1] {
                mesh.add_triangle(a + k, b + k, a + k + 1);
                mesh.add_triangle(b + k, b + k + 1, a + k + 1);
            }
        }
        Shape::mesh(mesh)
    }

    pub(super) fn texture(
        &self,
        id: egui::TextureId,
        uv: Rect,
        tint: Color32,
        feather: f32,
    ) -> Shape {
        if self.points.is_empty() {
            return Shape::Rect(
                egui::epaint::RectShape::filled(self.rect, 0., tint).with_texture(id, uv),
            );
        }
        let mut mesh = Mesh::with_texture(id);
        let count = self.points.len() as u32;
        mesh.vertices.reserve(1 + 2 * count as usize);
        mesh.indices.reserve(9 * count as usize);
        let vertex = |pos: Pos2, color| Vertex {
            pos,
            color,
            uv: uv.min + (pos - self.rect.min) / self.rect.size() * uv.size(),
        };
        mesh.vertices.push(vertex(self.rect.center(), tint));
        // 向内保留一像素的抗锯齿过渡，避免高分屏上多层采样叠出白色锯齿。
        for (&pos, &normal) in self.points.iter().zip(&self.normals) {
            mesh.vertices.push(vertex(pos - normal * feather, tint));
            mesh.vertices.push(vertex(pos, Color32::TRANSPARENT));
        }
        for i in 0..count {
            let a = 1 + i * 2;
            let b = 1 + ((i + 1) % count) * 2;
            mesh.add_triangle(0, a, b);
            mesh.add_triangle(a, a + 1, b);
            mesh.add_triangle(b, a + 1, b + 1);
        }
        Shape::mesh(mesh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contour_is_convex_symmetric_and_preserves_straight_edges() {
        let rect = Rect::from_min_size(pos2(2., 4.), vec2(160., 38.));
        assert!(Outline::new(rect, 0.).points.is_empty());
        for r in [1., 8., 16., 28.] {
            let shape = Outline::new(rect, r);
            let n = shape.points.len();
            assert_eq!(n % 4, 0);
            assert!(shape.points.iter().all(|p| rect.expand(0.001).contains(*p)));
            for i in 0..n {
                let a = shape.points[i];
                let b = shape.points[(i + 1) % n];
                let c = shape.points[(i + 2) % n];
                let opposite = shape.points[(i + n / 2) % n];
                assert!(a.lerp(opposite, 0.5).distance(rect.center()) < 0.001);
                let v = b - a;
                let w = c - b;
                assert!(v.x * w.y - v.y * w.x > -0.0001);
            }
        }
    }
}
