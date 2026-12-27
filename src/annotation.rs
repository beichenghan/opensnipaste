use crate::render::{
    apply_blur_rect, apply_brush_filter, apply_mosaic_rect, draw_line, draw_snipaste_arrow,
    draw_text, fill_circle, fill_rect, make_paint, measure_text, stroke_circle, stroke_rect,
};
use tiny_skia::{FillRule, LineCap, LineJoin, PathBuilder, Pixmap, Rect, Stroke, Transform};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    None,
    Rect,
    Ellipse,
    Line,
    Arrow,
    Pencil,
    Marker,
    Mosaic,
    Blur,
    Text,
    StepNumber,
    Eraser,
}

#[derive(Debug, Clone)]
pub struct ToolStyle {
    pub color: [u8; 3],
    pub stroke_width: f32,
    pub filled: bool,
    pub font_size: f32,
    pub bold: bool,
    pub privacy_brush_mode: bool, // true = freehand brush, false = rectangle region
    pub privacy_strength: i32,    // mosaic block size or blur radius
}

impl Default for ToolStyle {
    fn default() -> Self {
        Self {
            color: [242, 56, 56], // Snipaste signature red
            stroke_width: 3.0,
            filled: false,
            font_size: 20.0,
            bold: true,
            privacy_brush_mode: true,
            privacy_strength: 10,
        }
    }
}

pub const PALETTE_COLORS: &[[u8; 3]] = &[
    [242, 56, 56],   // Red
    [255, 145, 0],   // Orange
    [250, 212, 20],  // Yellow
    [46, 196, 86],   // Green
    [0, 188, 212],   // Cyan
    [32, 140, 255],  // Blue
    [156, 80, 240],  // Purple
    [255, 105, 180], // Pink
    [30, 32, 36],    // Black
    [255, 255, 255], // White
];

#[derive(Debug, Clone)]
pub enum AnnotationItem {
    Rect {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [u8; 3],
        width: f32,
        filled: bool,
    },
    Ellipse {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [u8; 3],
        width: f32,
        filled: bool,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [u8; 3],
        width: f32,
    },
    Arrow {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [u8; 3],
        width: f32,
    },
    Freehand {
        points: Vec<(f32, f32)>,
        color: [u8; 3],
        alpha: u8,
        width: f32,
    },
    MosaicRect {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        block: i32,
    },
    BlurRect {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        radius: i32,
    },
    MosaicBrush {
        points: Vec<(f32, f32)>,
        radius: f32,
        block: i32,
    },
    BlurBrush {
        points: Vec<(f32, f32)>,
        radius: f32,
        strength: i32,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: [u8; 3],
        font_size: f32,
        bold: bool,
    },
    StepNumber {
        x: f32,
        y: f32,
        number: u32,
        color: [u8; 3],
        radius: f32,
    },
    EraserStroke {
        points: Vec<(f32, f32)>,
        radius: f32,
    },
}

impl AnnotationItem {
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        match self {
            AnnotationItem::Rect { x1, y1, x2, y2, .. }
            | AnnotationItem::Ellipse { x1, y1, x2, y2, .. }
            | AnnotationItem::Line { x1, y1, x2, y2, .. }
            | AnnotationItem::Arrow { x1, y1, x2, y2, .. }
            | AnnotationItem::MosaicRect { x1, y1, x2, y2, .. }
            | AnnotationItem::BlurRect { x1, y1, x2, y2, .. } => {
                (x1.min(*x2), y1.min(*y2), x1.max(*x2), y1.max(*y2))
            }
            AnnotationItem::Freehand { points, width, .. } => {
                points_bounds(points, *width)
            }
            AnnotationItem::MosaicBrush { points, radius, .. }
            | AnnotationItem::BlurBrush { points, radius, .. }
            | AnnotationItem::EraserStroke { points, radius } => {
                points_bounds(points, *radius * 2.0)
            }
            AnnotationItem::Text {
                x,
                y,
                text,
                font_size,
                bold,
                ..
            } => {
                let (w, h) = measure_text(text, *font_size, *bold, false);
                (*x, *y, *x + w.max(20.0), *y + h.max(*font_size))
            }
            AnnotationItem::StepNumber { x, y, radius, .. } => {
                (*x - *radius, *y - *radius, *x + *radius, *y + *radius)
            }
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        let pad = 8.0;
        px >= x0 - pad && px <= x1 + pad && py >= y0 - pad && py <= y1 + pad
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        match self {
            AnnotationItem::Rect { x1, y1, x2, y2, .. }
            | AnnotationItem::Ellipse { x1, y1, x2, y2, .. }
            | AnnotationItem::Line { x1, y1, x2, y2, .. }
            | AnnotationItem::Arrow { x1, y1, x2, y2, .. }
            | AnnotationItem::MosaicRect { x1, y1, x2, y2, .. }
            | AnnotationItem::BlurRect { x1, y1, x2, y2, .. } => {
                *x1 += dx;
                *y1 += dy;
                *x2 += dx;
                *y2 += dy;
            }
            AnnotationItem::Freehand { points, .. }
            | AnnotationItem::MosaicBrush { points, .. }
            | AnnotationItem::BlurBrush { points, .. }
            | AnnotationItem::EraserStroke { points, .. } => {
                for p in points.iter_mut() {
                    p.0 += dx;
                    p.1 += dy;
                }
            }
            AnnotationItem::Text { x, y, .. } | AnnotationItem::StepNumber { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
        }
    }

    pub fn render(
        &self,
        pixmap: &mut Pixmap,
        ox: f32,
        oy: f32,
        clean_base: Option<&Pixmap>,
    ) {
        match self {
            AnnotationItem::Rect {
                x1,
                y1,
                x2,
                y2,
                color,
                width,
                filled,
            } => {
                let rx = x1.min(*x2) - ox;
                let ry = y1.min(*y2) - oy;
                let rw = (x2 - x1).abs();
                let rh = (y2 - y1).abs();
                if *filled {
                    fill_rect(pixmap, rx, ry, rw, rh, [color[0], color[1], color[2], 255]);
                } else {
                    stroke_rect(
                        pixmap,
                        rx,
                        ry,
                        rw,
                        rh,
                        [color[0], color[1], color[2], 255],
                        *width,
                    );
                }
            }
            AnnotationItem::Ellipse {
                x1,
                y1,
                x2,
                y2,
                color,
                width,
                filled,
            } => {
                let rx = x1.min(*x2) - ox;
                let ry = y1.min(*y2) - oy;
                let rw = (x2 - x1).abs();
                let rh = (y2 - y1).abs();
                if let Some(rect) = Rect::from_xywh(rx, ry, rw, rh) {
                    if let Some(path) = PathBuilder::from_oval(rect) {
                        let paint = make_paint(color[0], color[1], color[2], 255);
                        if *filled {
                            pixmap.fill_path(
                                &path,
                                &paint,
                                FillRule::Winding,
                                Transform::identity(),
                                None,
                            );
                        } else {
                            let stroke = Stroke {
                                width: *width,
                                ..Stroke::default()
                            };
                            pixmap.stroke_path(
                                &path,
                                &paint,
                                &stroke,
                                Transform::identity(),
                                None,
                            );
                        }
                    }
                }
            }
            AnnotationItem::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                width,
            } => {
                draw_line(
                    pixmap,
                    *x1 - ox,
                    *y1 - oy,
                    *x2 - ox,
                    *y2 - oy,
                    [color[0], color[1], color[2], 255],
                    *width,
                );
            }
            AnnotationItem::Arrow {
                x1,
                y1,
                x2,
                y2,
                color,
                width,
            } => {
                draw_snipaste_arrow(
                    pixmap,
                    *x1 - ox,
                    *y1 - oy,
                    *x2 - ox,
                    *y2 - oy,
                    [color[0], color[1], color[2], 255],
                    *width,
                );
            }
            AnnotationItem::Freehand {
                points,
                color,
                alpha,
                width,
            } => {
                if points.is_empty() {
                    return;
                }
                let mut pb = PathBuilder::new();
                pb.move_to(points[0].0 - ox, points[0].1 - oy);
                if points.len() == 1 {
                    pb.line_to(points[0].0 - ox + 0.5, points[0].1 - oy + 0.5);
                } else {
                    for i in 1..points.len() {
                        let prev = points[i - 1];
                        let curr = points[i];
                        let mx = (prev.0 + curr.0) * 0.5 - ox;
                        let my = (prev.1 + curr.1) * 0.5 - oy;
                        pb.quad_to(prev.0 - ox, prev.1 - oy, mx, my);
                    }
                    let last = points[points.len() - 1];
                    pb.line_to(last.0 - ox, last.1 - oy);
                }
                if let Some(path) = pb.finish() {
                    let paint = make_paint(color[0], color[1], color[2], *alpha);
                    let stroke = Stroke {
                        width: *width,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
            AnnotationItem::MosaicRect {
                x1,
                y1,
                x2,
                y2,
                block,
            } => {
                let rx = (x1.min(*x2) - ox).round() as i32;
                let ry = (y1.min(*y2) - oy).round() as i32;
                let rw = (x2 - x1).abs().round() as i32;
                let rh = (y2 - y1).abs().round() as i32;
                apply_mosaic_rect(pixmap, rx, ry, rw, rh, *block);
            }
            AnnotationItem::BlurRect {
                x1,
                y1,
                x2,
                y2,
                radius,
            } => {
                let rx = (x1.min(*x2) - ox).round() as i32;
                let ry = (y1.min(*y2) - oy).round() as i32;
                let rw = (x2 - x1).abs().round() as i32;
                let rh = (y2 - y1).abs().round() as i32;
                apply_blur_rect(pixmap, rx, ry, rw, rh, *radius);
            }
            AnnotationItem::MosaicBrush {
                points,
                radius,
                block,
            } => {
                let shifted: Vec<(f32, f32)> = points.iter().map(|&(x, y)| (x - ox, y - oy)).collect();
                apply_brush_filter(pixmap, &shifted, *radius, false, *block);
            }
            AnnotationItem::BlurBrush {
                points,
                radius,
                strength,
            } => {
                let shifted: Vec<(f32, f32)> = points.iter().map(|&(x, y)| (x - ox, y - oy)).collect();
                apply_brush_filter(pixmap, &shifted, *radius, true, *strength);
            }
            AnnotationItem::Text {
                x,
                y,
                text,
                color,
                font_size,
                bold,
            } => {
                draw_text(
                    pixmap,
                    *x - ox,
                    *y - oy,
                    text,
                    *font_size,
                    [color[0], color[1], color[2], 255],
                    *bold,
                    false,
                    true,
                );
            }
            AnnotationItem::StepNumber {
                x,
                y,
                number,
                color,
                radius,
            } => {
                let cx = *x - ox;
                let cy = *y - oy;
                fill_circle(pixmap, cx + 1.5, cy + 2.0, *radius, [0, 0, 0, 90]);
                fill_circle(
                    pixmap,
                    cx,
                    cy,
                    *radius,
                    [color[0], color[1], color[2], 255],
                );
                stroke_circle(pixmap, cx, cy, *radius, [255, 255, 255, 240], 1.8);
                let label = number.to_string();
                let font_px = *radius * 1.15;
                let (tw, th) = measure_text(&label, font_px, true, false);
                draw_text(
                    pixmap,
                    cx - tw * 0.5,
                    cy - th * 0.48,
                    &label,
                    font_px,
                    [255, 255, 255, 255],
                    true,
                    false,
                    false,
                );
            }
            AnnotationItem::EraserStroke { points, radius } => {
                let Some(base) = clean_base else {
                    return;
                };
                if base.width() != pixmap.width() || base.height() != pixmap.height() {
                    return;
                }
                let pw = pixmap.width() as i32;
                let ph = pixmap.height() as i32;
                let r = radius.max(4.0);
                let r2 = r * r;
                let dst = pixmap.data_mut();
                let src = base.data();
                for &(px, py) in points {
                    let cx = px - ox;
                    let cy = py - oy;
                    let x0 = ((cx - r).floor() as i32).clamp(0, (pw - 1).max(0));
                    let y0 = ((cy - r).floor() as i32).clamp(0, (ph - 1).max(0));
                    let x1 = ((cx + r).ceil() as i32).clamp(0, (pw - 1).max(0));
                    let y1 = ((cy + r).ceil() as i32).clamp(0, (ph - 1).max(0));
                    for iy in y0..=y1 {
                        let dy = iy as f32 - cy;
                        for ix in x0..=x1 {
                            let dx = ix as f32 - cx;
                            if dx * dx + dy * dy <= r2 {
                                let i = ((iy * pw + ix) * 4) as usize;
                                dst[i..i + 4].copy_from_slice(&src[i..i + 4]);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn points_bounds(points: &[(f32, f32)], pad: f32) -> (f32, f32, f32, f32) {
    if points.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mut x0 = f32::MAX;
    let mut y0 = f32::MAX;
    let mut x1 = f32::MIN;
    let mut y1 = f32::MIN;
    for &(x, y) in points {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    (x0 - pad, y0 - pad, x1 + pad, y1 + pad)
}

#[derive(Debug, Clone, Default)]
pub struct AnnotationDoc {
    pub items: Vec<AnnotationItem>,
    pub redo_stack: Vec<AnnotationItem>,
    pub selected: Option<usize>,
}

impl AnnotationDoc {
    pub fn push(&mut self, item: AnnotationItem) {
        self.items.push(item);
        self.redo_stack.clear();
        self.selected = None;
    }

    pub fn undo(&mut self) -> bool {
        if let Some(item) = self.items.pop() {
            self.redo_stack.push(item);
            self.selected = None;
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(item) = self.redo_stack.pop() {
            self.items.push(item);
            self.selected = None;
            true
        } else {
            false
        }
    }

    pub fn next_step_number(&self) -> u32 {
        let mut max_n = 0u32;
        for item in &self.items {
            if let AnnotationItem::StepNumber { number, .. } = item {
                max_n = max_n.max(*number);
            }
        }
        max_n + 1
    }

    pub fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        for (i, item) in self.items.iter().enumerate().rev() {
            if item.hit_test(x, y) {
                return Some(i);
            }
        }
        None
    }

    pub fn render_all(
        &self,
        pixmap: &mut Pixmap,
        ox: f32,
        oy: f32,
        clean_base: Option<&Pixmap>,
        draft: Option<&AnnotationItem>,
    ) {
        for (i, item) in self.items.iter().enumerate() {
            item.render(pixmap, ox, oy, clean_base);
            if self.selected == Some(i) {
                let (x0, y0, x1, y1) = item.bounds();
                stroke_rect(
                    pixmap,
                    x0 - ox - 3.0,
                    y0 - oy - 3.0,
                    (x1 - x0) + 6.0,
                    (y1 - y0) + 6.0,
                    [32, 160, 255, 220],
                    1.5,
                );
            }
        }
        if let Some(d) = draft {
            d.render(pixmap, ox, oy, clean_base);
        }
    }
}
