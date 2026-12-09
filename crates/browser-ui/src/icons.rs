//! Crisp custom vector icon rendering via `egui::Painter` primitives.
//! Eliminates all missing Unicode glyph boxes (`□`) across Windows, macOS, and Linux.

use egui::{
    epaint::PathShape, Color32, CornerRadius, Painter, Pos2, Rect, Response, Sense, Stroke, Ui,
    Vec2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorIcon {
    Back,
    Forward,
    Reload,
    Lock,
    Shield,
    StarFilled,
    StarOutline,
    Vault,
    Extensions,
    DevTools,
    Sparkle,
    Plus,
    Close,
    Minimize,
    Maximize,
    Restore,
    Hibernated,
    MenuDots,
}

/// Interactive circular/pill icon button drawn strictly with vector primitives.
pub fn vector_icon_button(
    ui: &mut Ui,
    size: Vec2,
    icon: VectorIcon,
    color: Color32,
    hover_fill: Color32,
    active_ring: Option<Color32>,
    circular: bool,
    tooltip: &str,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter();

    let radius = if circular {
        CornerRadius::same((size.x.min(size.y) * 0.5) as u8)
    } else {
        CornerRadius::same(6)
    };

    if hovered {
        painter.rect_filled(rect, radius, hover_fill);
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0,
                active_ring.unwrap_or_else(|| Color32::from_rgba_unmultiplied(148, 163, 184, 70)),
            ),
            egui::StrokeKind::Inside,
        );
    } else if let Some(ring) = active_ring {
        painter.rect_filled(
            rect,
            radius,
            Color32::from_rgba_unmultiplied(ring.r(), ring.g(), ring.b(), 26),
        );
        painter.rect_stroke(rect, radius, Stroke::new(1.0, ring), egui::StrokeKind::Inside);
    }

    let icon_color = if hovered {
        Color32::WHITE
    } else {
        color
    };
    let icon_rect = rect.shrink(size.x.min(size.y) * 0.24);
    paint_icon(painter, icon_rect, icon, icon_color);

    resp.on_hover_text(tooltip)
}

pub fn paint_icon(painter: &Painter, rect: Rect, icon: VectorIcon, color: Color32) {
    let c = rect.center();
    let w = rect.width();
    let h = rect.height();
    let r = w.min(h) * 0.5;
    let stroke = Stroke::new(1.65, color);

    match icon {
        VectorIcon::Back => {
            let left = Pos2::new(c.x - r * 0.65, c.y);
            let right = Pos2::new(c.x + r * 0.65, c.y);
            painter.line_segment([left, right], stroke);
            painter.line_segment(
                [left, Pos2::new(c.x - r * 0.1, c.y - r * 0.55)],
                stroke,
            );
            painter.line_segment(
                [left, Pos2::new(c.x - r * 0.1, c.y + r * 0.55)],
                stroke,
            );
        }
        VectorIcon::Forward => {
            let left = Pos2::new(c.x - r * 0.65, c.y);
            let right = Pos2::new(c.x + r * 0.65, c.y);
            painter.line_segment([left, right], stroke);
            painter.line_segment(
                [right, Pos2::new(c.x + r * 0.1, c.y - r * 0.55)],
                stroke,
            );
            painter.line_segment(
                [right, Pos2::new(c.x + r * 0.1, c.y + r * 0.55)],
                stroke,
            );
        }
        VectorIcon::Reload => {
            let steps = 20;
            let rad = r * 0.68;
            let mut pts = Vec::with_capacity(steps + 1);
            let start = -0.35_f32;
            let end = std::f32::consts::PI * 1.45;
            for i in 0..=steps {
                let t = start + (end - start) * (i as f32 / steps as f32);
                pts.push(Pos2::new(c.x + t.cos() * rad, c.y + t.sin() * rad));
            }
            painter.add(PathShape::line(pts, stroke));
            let tip = Pos2::new(c.x + start.cos() * rad, c.y + start.sin() * rad);
            painter.line_segment([tip, Pos2::new(tip.x - r * 0.36, tip.y - r * 0.05)], stroke);
            painter.line_segment([tip, Pos2::new(tip.x + r * 0.06, tip.y - r * 0.36)], stroke);
        }
        VectorIcon::Lock => {
            let body = Rect::from_center_size(
                Pos2::new(c.x, c.y + r * 0.2),
                Vec2::new(r * 1.15, r * 0.9),
            );
            painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
            // Shackle arch
            let mut arch = Vec::with_capacity(9);
            for i in 0..=8 {
                let a = std::f32::consts::PI + (std::f32::consts::PI * i as f32 / 8.0);
                arch.push(Pos2::new(
                    c.x + a.cos() * (r * 0.34),
                    body.top() + a.sin() * (r * 0.42),
                ));
            }
            painter.add(PathShape::line(arch, stroke));
        }
        VectorIcon::Shield => {
            let pts = vec![
                Pos2::new(c.x, c.y - r * 0.8),
                Pos2::new(c.x + r * 0.68, c.y - r * 0.48),
                Pos2::new(c.x + r * 0.56, c.y + r * 0.25),
                Pos2::new(c.x, c.y + r * 0.82),
                Pos2::new(c.x - r * 0.56, c.y + r * 0.25),
                Pos2::new(c.x - r * 0.68, c.y - r * 0.48),
            ];
            painter.add(PathShape::closed_line(pts, stroke));
        }
        VectorIcon::StarFilled | VectorIcon::StarOutline => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10 {
                let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                let rad = if i % 2 == 0 { r * 0.78 } else { r * 0.34 };
                pts.push(Pos2::new(c.x + angle.cos() * rad, c.y + angle.sin() * rad));
            }
            if icon == VectorIcon::StarFilled {
                painter.add(PathShape::convex_polygon(pts, color, Stroke::NONE));
            } else {
                painter.add(PathShape::closed_line(pts, stroke));
            }
        }
        VectorIcon::Vault => {
            let outer = Rect::from_center_size(c, Vec2::splat(r * 1.45));
            painter.rect_stroke(outer, CornerRadius::same(3), stroke, egui::StrokeKind::Middle);
            painter.circle_stroke(c, r * 0.32, stroke);
            painter.circle_filled(c, 1.4, color);
        }
        VectorIcon::Extensions => {
            // 2x2 geometric modular grid with offset top-right square (clean puzzle/extension mark)
            let s = r * 0.55;
            let gap = r * 0.14;
            painter.rect_stroke(
                Rect::from_min_size(Pos2::new(c.x - s - gap, c.y - s - gap), Vec2::splat(s)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(
                Rect::from_min_size(Pos2::new(c.x - s - gap, c.y + gap), Vec2::splat(s)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(
                Rect::from_min_size(Pos2::new(c.x + gap, c.y + gap), Vec2::splat(s)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(c.x + gap * 1.4, c.y - s - gap * 1.4),
                    Vec2::splat(s * 0.92),
                ),
                CornerRadius::same(2),
                color,
            );
        }
        VectorIcon::DevTools => {
            // Crisp `< >` code brackets
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.25, c.y - r * 0.45),
                    Pos2::new(c.x - r * 0.72, c.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.72, c.y),
                    Pos2::new(c.x - r * 0.25, c.y + r * 0.45),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + r * 0.25, c.y - r * 0.45),
                    Pos2::new(c.x + r * 0.72, c.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + r * 0.72, c.y),
                    Pos2::new(c.x + r * 0.25, c.y + r * 0.45),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + r * 0.12, c.y - r * 0.55),
                    Pos2::new(c.x - r * 0.12, c.y + r * 0.55),
                ],
                stroke,
            );
        }
        VectorIcon::Sparkle => {
            let pts = vec![
                Pos2::new(c.x, c.y - r * 0.78),
                Pos2::new(c.x + r * 0.22, c.y - r * 0.22),
                Pos2::new(c.x + r * 0.78, c.y),
                Pos2::new(c.x + r * 0.22, c.y + r * 0.22),
                Pos2::new(c.x, c.y + r * 0.78),
                Pos2::new(c.x - r * 0.22, c.y + r * 0.22),
                Pos2::new(c.x - r * 0.78, c.y),
                Pos2::new(c.x - r * 0.22, c.y - r * 0.22),
            ];
            painter.add(PathShape::closed_line(pts, stroke));
        }
        VectorIcon::Plus => {
            painter.line_segment(
                [Pos2::new(c.x - r * 0.55, c.y), Pos2::new(c.x + r * 0.55, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y - r * 0.55), Pos2::new(c.x, c.y + r * 0.55)],
                stroke,
            );
        }
        VectorIcon::Close => {
            let d = r * 0.48;
            painter.line_segment([Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)], stroke);
            painter.line_segment([Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)], stroke);
        }
        VectorIcon::Minimize => {
            painter.line_segment(
                [Pos2::new(c.x - r * 0.55, c.y), Pos2::new(c.x + r * 0.55, c.y)],
                stroke,
            );
        }
        VectorIcon::Maximize => {
            let sq = Rect::from_center_size(c, Vec2::splat(r * 1.05));
            painter.rect_stroke(sq, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
        }
        VectorIcon::Restore => {
            let back = Rect::from_center_size(Pos2::new(c.x + r * 0.14, c.y - r * 0.14), Vec2::splat(r * 0.86));
            let front = Rect::from_center_size(Pos2::new(c.x - r * 0.12, c.y + r * 0.12), Vec2::splat(r * 0.86));
            painter.rect_stroke(back, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
            painter.rect_stroke(front, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
        }
        VectorIcon::Hibernated => {
            // Subtle half-ring crescent
            let steps = 12;
            let mut pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let a = -1.1 + 2.9 * (i as f32 / steps as f32);
                pts.push(Pos2::new(c.x + a.cos() * r * 0.6, c.y + a.sin() * r * 0.6));
            }
            painter.add(PathShape::line(pts, stroke));
        }
        VectorIcon::MenuDots => {
            for dy in [-r * 0.45, 0.0, r * 0.45] {
                painter.circle_filled(Pos2::new(c.x, c.y + dy), 1.4, color);
            }
        }
    }
}
