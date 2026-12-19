// Port of KiCad 10.0.8 eeschema/sch_screen.cpp (TestDanglingEnds) with the GetEndPoints and UpdateDanglingState
// functions of eeschema/sch_line.cpp, eeschema/sch_label.cpp, eeschema/sch_symbol.cpp and eeschema/sch_sheet.cpp:
// the dangling state that the painter reads, from geometry alone.

use std::collections::{HashMap, HashSet};

use kelvin_engine::geom::trigo::test_segment_hit;
use kelvin_engine::geom::V2;
use kelvin_engine::kiid::Kiid;
use kelvin_engine::sch::connectivity::grid::SegmentGrid;
use kelvin_engine::sch::items::LineLayer;
use kelvin_engine::sch::lib_symbol::LibItem;
use kelvin_engine::sch::screen::SchItem;
use kelvin_engine::sch::symbol::{Symbol, Transform};
use kelvin_engine::sch::LibSymbol;

use super::context::SheetContext;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndType {
    Pin,
    Label,
    SheetLabel,
    Wire,
    Bus,
    Junction,
    NoConnect,
    WireEntry,
}

struct End {
    kind: EndType,
    item: (usize, usize),
    position: V2,
}

#[derive(Clone, Debug, Default)]
pub struct Dangling {
    lines: HashMap<Kiid, (bool, bool)>,
    labels: HashSet<Kiid>,
    pins: HashSet<(Kiid, usize)>,
}

pub fn transform_coordinate(t: &Transform, p: V2) -> V2 {
    V2::new(t.x1 * p.x + t.y1 * p.y, t.x2 * p.x + t.y2 * p.y)
}

pub fn symbol_pins<'l>(symbol: &Symbol, lib: &'l LibSymbol) -> impl Iterator<Item = (usize, &'l kelvin_engine::sch::lib_symbol::Pin)> + 'l {
    let body_style = symbol.body_style;
    lib.items.iter().enumerate().filter_map(move |(k, item)| match item {
        LibItem::Pin(pin) if !(pin.body_style != 0 && body_style != 0 && body_style != pin.body_style) => Some((k, pin)),
        _ => None,
    })
}

impl Dangling {
    pub fn compute(sheet: &SheetContext) -> Dangling {
        Self::compute_with(sheet, true)
    }

    fn compute_with(sheet: &SheetContext, use_grid: bool) -> Dangling {
        let items = sheet.items();
        let lib = |symbol: &Symbol| sheet.screen.lib_symbols.get(&symbol.sch_symbol_library_name());
        let mut ends: Vec<End> = Vec::new();
        for (k, item) in items.iter().enumerate() {
            match item {
                SchItem::Line(line) if line.layer != LineLayer::Notes => {
                    let kind = if line.layer == LineLayer::Bus { EndType::Bus } else { EndType::Wire };
                    ends.push(End { kind, item: (k, 0), position: line.start });
                    ends.push(End { kind, item: (k, 0), position: line.end });
                }
                SchItem::Label(label) => ends.push(End { kind: EndType::Label, item: (k, 0), position: label.text.pos }),
                SchItem::Junction(junction) => ends.push(End { kind: EndType::Junction, item: (k, 0), position: junction.position }),
                SchItem::NoConnect(nc) => ends.push(End { kind: EndType::NoConnect, item: (k, 0), position: nc.position }),
                SchItem::BusEntry(entry) => {
                    ends.push(End { kind: EndType::WireEntry, item: (k, 0), position: entry.position });
                    ends.push(End { kind: EndType::WireEntry, item: (k, 0), position: entry.position + entry.size });
                }
                SchItem::Sheet(s) => {
                    for (j, pin) in s.pins.iter().enumerate() {
                        ends.push(End { kind: EndType::SheetLabel, item: (k, j + 1), position: pin.text.pos });
                    }
                }
                SchItem::Symbol(symbol) => {
                    let Some(lib) = lib(symbol) else { continue };
                    let unit = sheet.unit_selection(symbol);
                    for (_, pin) in symbol_pins(symbol, lib) {
                        if pin.unit != 0 && unit != 0 && unit != pin.unit {
                            continue;
                        }
                        let position = transform_coordinate(&symbol.transform, pin.position) + symbol.position;
                        ends.push(End { kind: EndType::Pin, item: (k, 0), position });
                    }
                }
                _ => {}
            }
        }
        let mut by_position: HashMap<V2, Vec<usize>> = HashMap::new();
        for (k, end) in ends.iter().enumerate() {
            by_position.entry(end.position).or_default().push(k);
        }
        let at = |p: V2| by_position.get(&p).into_iter().flatten().map(|&k| &ends[k]);
        let segments: Vec<(V2, V2)> = items
            .iter()
            .filter_map(|item| match item {
                SchItem::Line(line) if line.layer != LineLayer::Notes => Some((line.start, line.end)),
                _ => None,
            })
            .collect();
        let grid = SegmentGrid::new(segments.iter().map(|&(start, end)| (start, end, 1)));
        let on_line = |pos: V2| {
            if use_grid {
                grid.near(pos).any(|k| test_segment_hit(pos, segments[k as usize].0, segments[k as usize].1, 1))
            } else {
                segments.iter().any(|&(start, end)| test_segment_hit(pos, start, end, 1))
            }
        };
        let mut out = Dangling::default();
        for (k, item) in items.iter().enumerate() {
            match item {
                SchItem::Line(line) if line.layer != LineLayer::Notes => {
                    let wire = line.layer == LineLayer::Wire;
                    let connects = |end: &End| {
                        end.item.0 != k
                            && if wire {
                                end.kind != EndType::Bus
                            } else {
                                end.kind != EndType::Wire && end.kind != EndType::Pin
                            }
                    };
                    let start = !at(line.start).any(connects);
                    let end = !at(line.end).any(connects);
                    out.lines.insert(line.uuid, (start, end));
                }
                SchItem::Label(label) => {
                    if label_dangling(&on_line, at(label.text.pos), (k, 0), label.text.pos) {
                        out.labels.insert(label.uuid);
                    }
                }
                SchItem::Sheet(s) => {
                    for (j, pin) in s.pins.iter().enumerate() {
                        if label_dangling(&on_line, at(pin.text.pos), (k, j + 1), pin.text.pos) {
                            out.labels.insert(pin.uuid);
                        }
                    }
                }
                SchItem::Symbol(symbol) => {
                    let Some(lib) = lib(symbol) else { continue };
                    for (index, pin) in symbol_pins(symbol, lib) {
                        let position = transform_coordinate(&symbol.transform, pin.position) + symbol.position;
                        let connected = at(position).any(|end| {
                            end.item.0 != k
                                && matches!(end.kind, EndType::Pin | EndType::Label | EndType::SheetLabel | EndType::Wire | EndType::NoConnect | EndType::Junction)
                        });
                        if !connected {
                            out.pins.insert((symbol.uuid, index));
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn differing(&self, other: &Dangling) -> HashSet<Kiid> {
        let lines = self.lines.keys().chain(other.lines.keys()).filter(|&&line| self.line_ends(line) != other.line_ends(line)).copied();
        let labels = self.labels.symmetric_difference(&other.labels).copied();
        let pins = self.pins.symmetric_difference(&other.pins).map(|&(symbol, _)| symbol);
        lines.chain(labels).chain(pins).collect()
    }

    pub fn line_ends(&self, line: Kiid) -> (bool, bool) {
        self.lines.get(&line).copied().unwrap_or((false, false))
    }

    pub fn is_label_dangling(&self, label: Kiid) -> bool {
        self.labels.contains(&label)
    }

    pub fn is_pin_dangling(&self, symbol: Kiid, lib_item: usize) -> bool {
        self.pins.contains(&(symbol, lib_item))
    }
}

fn label_dangling<'e>(on_line: &impl Fn(V2) -> bool, mut here: impl Iterator<Item = &'e End>, me: (usize, usize), pos: V2) -> bool {
    if here.any(|end| end.item != me && matches!(end.kind, EndType::Pin | EndType::NoConnect | EndType::Label | EndType::SheetLabel)) {
        return false;
    }
    !on_line(pos)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;

    fn corpus(name: &str) -> PathBuf {
        let file = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos").join(name).join(format!("{name}.kicad_sch"));
        assert!(file.is_file(), "the {name} demo schematic is under KELVIN_REF at {file:?}");
        file
    }

    #[test]
    #[ignore = "release: Segment-grid dangling labels equal full scan on four corpus schematics, all sheets"]
    fn the_segment_grid_finds_the_same_dangling_labels_as_a_scan_of_every_line() {
        let mut checked = 0;
        for name in ["vme-wren", "jetson-agx-thor-baseboard", "pic_programmer", "complex_hierarchy"] {
            let file = corpus(name);
            let loaded = kelvin_engine::sch::eeschema_helpers::load_schematic(&file).unwrap();
            let (mut grid_time, mut scan_time) = (0.0, 0.0);
            for sheet in 0..loaded.schematic.hierarchy.len() {
                let context = SheetContext::new(&loaded.schematic, sheet, &[]);
                let start = Instant::now();
                let with_grid = Dangling::compute_with(&context, true);
                grid_time += start.elapsed().as_secs_f64();
                let start = Instant::now();
                let scanned = Dangling::compute_with(&context, false);
                scan_time += start.elapsed().as_secs_f64();
                assert!(with_grid.differing(&scanned).is_empty(), "{name} sheet {sheet}");
                assert_eq!(with_grid.labels, scanned.labels, "{name} sheet {sheet}");
                checked += 1;
            }
            eprintln!("dangling {name}: grid {:.2} ms, scan {:.2} ms over {} sheets", grid_time * 1e3, scan_time * 1e3, loaded.schematic.hierarchy.len());
        }
        assert!(checked > 0);
    }
}
