use std::collections::HashSet;

use kelvin_engine::geom::V2;
use kelvin_engine::kiid::Kiid;
use kelvin_engine::sch::items::{Line, LineLayer};
use kelvin_engine::sch::screen::SchItem;

use crate::scene::{Emphasis, Handle, Scene};

use super::build::{SheetLayers, paint_item};
use super::context::SheetContext;
use super::dangling::Dangling;
use super::gal::Prim;
use super::inputs::Connectivity;
use super::painter::{Painter, is_background_layer};
use super::settings::{SchRenderSettings, SchematicSettings};

const HOP_REACH: i32 = 10_000;

pub struct SheetPaint {
    prims: Vec<Prim>,
    items: Vec<Kiid>,
}

pub struct SheetPatch {
    scene: u64,
    inserted: Vec<Handle>,
    hidden: Vec<(Handle, Emphasis)>,
}

fn wire(item: &SchItem) -> Option<&Line> {
    match item {
        SchItem::Line(line) if line.layer != LineLayer::Notes => Some(line),
        _ => None,
    }
}

fn near(a: &Line, b: &Line) -> bool {
    let span = |line: &Line| (V2::new(line.start.x.min(line.end.x), line.start.y.min(line.end.y)), V2::new(line.start.x.max(line.end.x), line.start.y.max(line.end.y)));
    let ((alo, ahi), (blo, bhi)) = (span(a), span(b));
    alo.x <= bhi.x + HOP_REACH && blo.x <= ahi.x + HOP_REACH && alo.y <= bhi.y + HOP_REACH && blo.y <= ahi.y + HOP_REACH
}

pub fn repainted(before: &[SchItem], was: &Dangling, after: &SheetContext, now: &Dangling, changed: &HashSet<Kiid>, removed: &HashSet<Kiid>, schematic: &SchematicSettings) -> HashSet<Kiid> {
    let dangling = was.differing(now);
    let mut out: HashSet<Kiid> = changed.clone();
    for item in after.items() {
        let moved_dangling = match item {
            SchItem::Sheet(sheet) => dangling.contains(&sheet.uuid) || sheet.pins.iter().any(|pin| dangling.contains(&pin.uuid)),
            _ => dangling.contains(&item.uuid()),
        };
        if moved_dangling {
            out.insert(item.uuid());
        }
    }
    if schematic.hop_over_scale() > 0.0 {
        let touched = |item: &&SchItem| changed.contains(&item.uuid()) || removed.contains(&item.uuid());
        let moved: Vec<&Line> = before.iter().chain(after.items()).filter(touched).filter_map(wire).collect();
        out.extend(after.items().iter().filter(|item| wire(item).is_some_and(|line| moved.iter().any(|other| near(line, other)))).map(SchItem::uuid));
    }
    out
}

pub fn paint_items(sheet: &SheetContext, settings: &SchRenderSettings, schematic: &SchematicSettings, conn: &Connectivity, dangling: &Dangling, wanted: &HashSet<Kiid>) -> SheetPaint {
    let painter = Painter { settings, schematic, conn, sheet, dangling };
    let mut prims = Vec::new();
    for (index, item) in sheet.items().iter().enumerate() {
        if wanted.contains(&item.uuid()) {
            paint_item(&painter, &mut prims, index, item);
        }
    }
    SheetPaint { prims, items: sheet.items().iter().map(SchItem::uuid).collect() }
}

impl SheetPatch {
    pub fn apply(scene: &mut Scene, layers: &mut SheetLayers, settings: &SchRenderSettings, hide: impl IntoIterator<Item = Handle>, paint: &SheetPaint, emphasis: impl Fn(Kiid, bool) -> Emphasis) -> SheetPatch {
        let mut hidden = Vec::new();
        for handle in hide {
            hidden.push((handle, scene.emphasis(handle)));
        }
        let looks: Vec<Emphasis> = paint.prims.iter().map(|prim| emphasis(paint.items[prim.item], is_background_layer(prim.layer))).collect();
        for &(handle, _) in &hidden {
            scene.set_emphasis(handle, Emphasis::Hidden);
        }
        let mut inserted = Vec::with_capacity(paint.prims.len());
        for (prim, look) in layers.in_draw_order(&paint.prims).into_iter().map(|k| (&paint.prims[k], looks[k])) {
            let handle = layers.insert(scene, settings, prim);
            scene.set_emphasis(handle, look);
            inserted.push(handle);
        }
        SheetPatch { scene: scene.serial(), inserted, hidden }
    }

    pub fn undo(self, scene: &mut Scene) {
        if scene.serial() != self.scene {
            return;
        }
        for handle in self.inserted {
            scene.remove(handle);
        }
        for (handle, was) in self.hidden {
            scene.set_emphasis(handle, was);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use kelvin_engine::core::Engine;
    use kelvin_engine::sch::hierarchy::Schematic;

    use super::*;

    const GRID_NM: i64 = 1_270_000;

    fn pic_programmer(name: &str) -> Engine {
        let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos/pic_programmer");
        assert!(source.is_dir(), "the pic_programmer demo is under KELVIN_REF at {source:?}");
        let copy = crate::model3d::synth::tests::scratch(&format!("patch-{name}"));
        for entry in std::fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() {
                std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
            }
        }
        Engine::open(&copy.join("pic_programmer.kicad_sch")).unwrap()
    }

    fn painted(schematic: &Schematic, settings: &SchematicSettings, dangling: &Dangling) -> HashMap<Kiid, Vec<String>> {
        let sheet = SheetContext::new(schematic, 0, &settings.text_vars);
        let render = SchRenderSettings::editor(settings);
        let all: HashSet<Kiid> = sheet.items().iter().map(SchItem::uuid).collect();
        let paint = paint_items(&sheet, &render, settings, &Connectivity::defaults(settings), dangling, &all);
        let mut out: HashMap<Kiid, Vec<String>> = HashMap::new();
        for prim in &paint.prims {
            out.entry(paint.items[prim.item]).or_default().push(format!("{} {} {:?} {:?}", prim.layer, prim.part, prim.color, prim.shape));
        }
        out
    }

    #[test]
    #[ignore = "release: Non-repainted items paint unchanged through drag frames on pic_programmer; repaint share <40%"]
    fn every_item_that_a_drag_does_not_repaint_paints_as_it_did_before() {
        let mut engine = pic_programmer("drag");
        let schematic = engine.design().schematic.as_ref().unwrap();
        let symbols: Vec<Kiid> = SheetContext::new(schematic, 0, &[]).items().iter().filter(|item| matches!(item, SchItem::Symbol(_))).map(SchItem::uuid).step_by(3).take(8).collect();
        assert!(symbols.len() == 8);
        for hop in [0, 3] {
            let settings = SchematicSettings { hop_over_size_choice: hop, ..SchematicSettings::default() };
            let mut repainted_most = 0;
            for &symbol in &symbols {
                let session = engine.drag_session(&[symbol], &[], None).unwrap();
                let schematic = engine.design().schematic.as_ref().unwrap();
                let base = SheetContext::new(schematic, 0, &settings.text_vars);
                let before = base.items().to_vec();
                let was = Dangling::compute(&base);
                let old = painted(schematic, &settings, &was);
                for (x, y) in [(4, 0), (0, 4), (-6, 2), (16, -8)] {
                    let (_, share) = engine
                        .drag_frame(&session, x * GRID_NM, y * GRID_NM, |design, frame| {
                            let schematic = design.schematic.as_ref().unwrap();
                            let sheet = SheetContext::new(schematic, 0, &settings.text_vars);
                            let now = Dangling::compute(&sheet);
                            let wanted = repainted(&before, &was, &sheet, &now, &frame.changed, &frame.removed, &settings);
                            let new = painted(schematic, &settings, &now);
                            for item in sheet.items() {
                                let id = item.uuid();
                                if !wanted.contains(&id) {
                                    assert_eq!(new.get(&id), old.get(&id), "{symbol} dragged by {x},{y} with hop-over {hop}: {item:?} changed and was not repainted");
                                }
                            }
                            for item in &before {
                                let id = item.uuid();
                                assert!(sheet.items().iter().any(|now| now.uuid() == id) || frame.removed.contains(&id), "{id} left the sheet unannounced");
                            }
                            wanted.len() * 100 / sheet.items().len()
                        })
                        .unwrap();
                    repainted_most = repainted_most.max(share);
                }
            }
            assert!(repainted_most < 40, "a drag repaints a small part of the sheet, not {repainted_most} %");
        }
    }
}
