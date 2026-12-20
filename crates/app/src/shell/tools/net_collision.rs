// Port of KiCad 10.0.8 eeschema/tools/sch_drag_net_collision.cpp: the overlay that Update draws (a filled circle with a stroke
// at each collision, two circles joined by a line at each disconnection, the stroke width in pixels from
// selection.drag_net_collision_width) and the warning cursor of AdjustCursor, over the markers of
// the engine's drag frame.

use kelvin_engine::core::sch_drag::DragMarkers;
use kelvin_engine::geom::V2;
use kelvin_engine::settings::color4d::Color4d;
use kelvin_engine::settings::layer_ids::LAYER_DRAG_NET_COLLISION;
use rune::{Color, El, LineCap, Shape, canvas, color};

use super::super::State;
use super::{per_point, screen};
use crate::theme::schematic::sheet_colors;

const FILL_ALPHA: f64 = 0.35;
const RING_SEGMENTS: usize = 32;

#[derive(Default)]
pub struct NetCollision {
    collisions: Vec<(V2, f64)>,
    disconnections: Vec<(V2, V2, f64)>,
}

impl NetCollision {
    pub fn warns(&self) -> bool {
        !self.collisions.is_empty() || !self.disconnections.is_empty()
    }
}

impl NetCollision {
    pub fn of(markers: DragMarkers) -> NetCollision {
        NetCollision { collisions: markers.collisions, disconnections: markers.disconnections }
    }
}

fn base_color(s: &State) -> Color4d {
    let themed = sheet_colors(s.ui.layer_colors, &s.theme.c, s.ui.user_theme.as_deref()).into_iter().find(|(layer, _)| *layer == LAYER_DRAG_NET_COLLISION);
    match themed {
        Some((_, themed)) if themed != Color4d::UNSPECIFIED => themed,
        _ => Color4d::new(1.0, 0.0, 0.0, 0.8),
    }
}

fn tinted(base: &Color4d, alpha: f64) -> Color {
    let channel = |value: f64| color::srgb_decode(value as f32);
    Color { r: channel(base.r), g: channel(base.g), b: channel(base.b), a: alpha as f32 }
}

fn ring(center: [f32; 2], radius: f32) -> Vec<[f32; 2]> {
    (0..=RING_SEGMENTS)
        .map(|k| {
            let angle = k as f32 / RING_SEGMENTS as f32 * std::f32::consts::TAU;
            [center[0] + radius * angle.cos(), center[1] + radius * angle.sin()]
        })
        .collect()
}

pub fn overlay(s: &State, found: &NetCollision) -> Vec<El> {
    if !found.warns() {
        return Vec::new();
    }
    let base = base_color(s);
    let base_alpha = if base.a <= 0.0 { 1.0 } else { base.a };
    let fill = tinted(&base, (base_alpha * FILL_ALPHA).clamp(0.05, 1.0));
    let stroke = tinted(&base, base_alpha.clamp(0.05, 1.0));
    let width = s.ui.eeschema.selection_drag_net_collision_width.max(1) as f32;
    let pixels = |radius: f64| (radius / per_point(s)) as f32;
    let mut shape = Shape::new();
    let circle = |shape: Shape, at: V2, radius: f64| {
        let points = ring(screen(s, at), pixels(radius));
        shape.fill(points.clone(), fill).stroke_with(points, true, width, LineCap::Butt, stroke)
    };
    for &(at, radius) in &found.collisions {
        shape = circle(shape, at, radius);
    }
    for &(a, b, radius) in &found.disconnections {
        shape = circle(shape, a, radius);
        shape = circle(shape, b, radius);
        shape = super::draw_marks::dashed(shape, &[screen(s, a), screen(s, b)], false, width.min(2.0), stroke);
    }
    let mut out = vec![canvas(shape).key("drag-net-collision").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))];
    if let Some(&(at, _)) = found.collisions.first() {
        let at = screen(s, at);
        out.push(super::draw_marks::value_pill(s, "Would join another net".to_owned(), [at[0] + 12.0, at[1] + 12.0]));
    } else if let Some(&(a, b, _)) = found.disconnections.first() {
        let (a, b) = (screen(s, a), screen(s, b));
        out.push(super::draw_marks::value_pill(s, "Wire end would detach".to_owned(), [(a[0] + b[0]) / 2.0 + 8.0, (a[1] + b[1]) / 2.0 + 8.0]));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::{Active, drag_collision_scene, edit};
    use crate::shell::{State, View, open};

    fn sallen_key(name: &str) -> PathBuf {
        let source = Path::new(&std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/simulation/sallen_key");
        let dir = crate::test_ref::scratch(&format!("app-net-collision-{name}"));
        for entry in std::fs::read_dir(source).unwrap().flatten() {
            std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
        }
        dir.join("sallen_key.kicad_pro")
    }

    #[test]
    fn a_drag_that_would_join_two_nets_draws_the_markers_with_the_warning_cursor_and_the_cancel_removes_them() {
        let mut s = State::blank();
        s.install(open::open(&sallen_key("joins"), s.look(), None).unwrap());
        s.set_view(View::Schematic);
        drag_collision_scene(&mut s);
        let Some(Active::Move(m)) = &s.tools.active else { panic!("the drag runs") };
        assert_eq!(m.net_collision.collisions.len(), 2);
        assert_eq!(m.net_collision.disconnections.len(), 2);
        assert!(edit::warns(&s));
        assert!(matches!(super::super::cursor_shape(&s), rune::Cursor::NotAllowed));
        assert_eq!(super::overlay(&s, &m.net_collision).len(), 2);
        edit::cancel(&mut s);
        assert!(!edit::warns(&s));
    }
}
