//! Pure-Rust 3D Orbital Particle Sphere & Glass Rings Renderer (Three.js Comet Aesthetic at <1MB RAM).

use crate::theme::{ACCENT_AMBER, ACCENT_CYAN, ACCENT_TEAL, ACCENT_VIOLET, BG_CHROME};
use egui::{Color32, Pos2, Rect, Stroke, Vec2};
use std::f32::consts::TAU;

pub struct OrbitalScene3D {
    particles: Vec<[f32; 3]>,
}

impl Default for OrbitalScene3D {
    fn default() -> Self {
        Self::new(520)
    }
}

impl OrbitalScene3D {
    pub fn new(count: usize) -> Self {
        // Fibonacci sphere distribution matching our Stitch Three.js scene
        let golden_ratio = (1.0 + 5.0_f32.sqrt()) * 0.5;
        let mut particles = Vec::with_capacity(count);
        for i in 0..count {
            let t = i as f32 + 0.5;
            let phi = (1.0 - 2.0 * t / (count as f32)).acos();
            let theta = TAU * t / golden_ratio;
            let r = 1.0 + ((i % 7) as f32 - 3.0) * 0.018;
            particles.push([
                r * phi.sin() * theta.cos(),
                r * phi.sin() * theta.sin(),
                r * phi.cos(),
            ]);
        }
        Self { particles }
    }

    pub fn paint(&self, painter: &egui::Painter, rect: Rect, time_secs: f32, pointer_norm: Vec2) {
        let center = rect.center();
        let radius = rect.width().min(rect.height()) * 0.31;

        // Ambient cosmic radial aura
        painter.circle_filled(
            center,
            radius * 1.45,
            Color32::from_rgba_unmultiplied(34, 211, 238, 12),
        );
        painter.circle_filled(
            center,
            radius * 1.05,
            Color32::from_rgba_unmultiplied(124, 58, 237, 14),
        );
        painter.circle_filled(
            center,
            radius * 0.62,
            Color32::from_rgba_unmultiplied(11, 16, 27, 210),
        );

        let yaw = time_secs * 0.42 + pointer_norm.x * 0.45;
        let pitch = 0.28 + (time_secs * 0.2).sin() * 0.08 + pointer_norm.y * 0.35;
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();

        let project = |p: [f32; 3]| -> (Pos2, f32) {
            let x1 = p[0] * cy + p[2] * sy;
            let z1 = -p[0] * sy + p[2] * cy;
            let y2 = p[1] * cp - z1 * sp;
            let z2 = p[1] * sp + z1 * cp;
            let depth = 3.4 / (3.4 - z2);
            (
                Pos2::new(center.x + x1 * radius * depth, center.y + y2 * radius * depth),
                z2,
            )
        };

        // Back orbital rings
        self.paint_ring(painter, center, radius * 1.52, 0.42, time_secs * 0.35, ACCENT_VIOLET, 90);
        self.paint_ring(painter, center, radius * 1.72, -0.30, -time_secs * 0.25, ACCENT_AMBER, 55);

        // Particle quantum sphere
        for (idx, p) in self.particles.iter().enumerate() {
            let (pos, z) = project(*p);
            let alpha = ((z + 1.2) * 0.45).clamp(0.15, 0.95);
            let base = if idx % 3 == 0 {
                ACCENT_TEAL
            } else if idx % 11 == 0 {
                ACCENT_VIOLET
            } else {
                ACCENT_CYAN
            };
            let color = Color32::from_rgba_unmultiplied(
                base.r(),
                base.g(),
                base.b(),
                (alpha * 220.0) as u8,
            );
            let dot_r = if z > 0.25 { 2.0 } else { 1.25 };
            painter.circle_filled(pos, dot_r, color);
        }

        // Front translucent primary orbital ring
        self.paint_ring(painter, center, radius * 1.38, 0.56, time_secs * 0.55, ACCENT_CYAN, 150);

        // Inner obsidian core rim
        painter.circle_stroke(
            center,
            radius * 0.62,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(34, 211, 238, 70)),
        );
        painter.circle_filled(
            center,
            radius * 0.14,
            Color32::from_rgba_unmultiplied(BG_CHROME.r(), BG_CHROME.g(), BG_CHROME.b(), 180),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_ring(
        &self,
        painter: &egui::Painter,
        center: Pos2,
        ring_radius: f32,
        tilt: f32,
        spin: f32,
        color: Color32,
        alpha: u8,
    ) {
        let segments = 72;
        let (st, ct) = tilt.sin_cos();
        let (ss, cs) = spin.sin_cos();
        let mut pts = Vec::with_capacity(segments + 1);
        for i in 0..=segments {
            let a = (i as f32 / segments as f32) * TAU;
            let x = a.cos();
            let z = a.sin();
            let rx = x * cs - z * ss;
            let rz = x * ss + z * cs;
            let ry = rz * st;
            let pz = rz * ct;
            let depth = 3.4 / (3.4 - pz * 0.7);
            pts.push(Pos2::new(
                center.x + rx * ring_radius * depth,
                center.y + ry * ring_radius * 0.38 * depth,
            ));
        }
        painter.add(egui::Shape::line(
            pts,
            Stroke::new(
                1.6,
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha),
            ),
        ));
    }
}
