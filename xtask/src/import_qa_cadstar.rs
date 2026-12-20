use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::import::cadstar::pcb_io;
use kelvin_engine::import::common::wx_log::WxLog;
use kelvin_engine::pcb::footprint::Footprint;
use kelvin_engine::pcb::item::Drawing;
use kelvin_engine::pcb::layer::{Lset, F_CU};
use kelvin_engine::pcb::parse_footprint;
use kelvin_engine::pcb::shape::{EdaShape, ShapeType};
use kelvin_engine::pcb::track::BoardTrack;

const SHOWN_DIFFERENCES: usize = 6;

pub fn run() -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let failures = qa_checks(&ref_root);
    for failure in &failures {
        println!("FAIL {failure}");
    }
    println!("import-qa-cadstar: {} failures", failures.len());
    if failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn multiset_differences(what: &str, kicad: &[String], ours: &[String]) -> Vec<String> {
    let mut only_kicad: Vec<&String> = Vec::new();
    let mut remaining: Vec<&String> = ours.iter().collect();
    for item in kicad {
        match remaining.iter().position(|o| *o == item) {
            Some(i) => {
                remaining.swap_remove(i);
            }
            None => only_kicad.push(item),
        }
    }
    let mut out = Vec::new();
    if !only_kicad.is_empty() || !remaining.is_empty() {
        out.push(format!("{what}: {} items only from kicad, {} only from kelvin", only_kicad.len(), remaining.len()));
    }
    let clip = |s: &str| if s.len() > 400 { format!("{}...", &s[..s.char_indices().nth(400).map_or(s.len(), |(i, _)| i)]) } else { s.to_string() };
    for item in only_kicad.iter().take(SHOWN_DIFFERENCES) {
        out.push(format!("  kicad:  {}", clip(item)));
    }
    for item in remaining.iter().take(SHOWN_DIFFERENCES) {
        out.push(format!("  kelvin: {}", clip(item)));
    }
    out
}


fn shape_key(shape: &EdaShape, layers: Lset, locked: bool) -> String {
    let geometry = if shape.shape == ShapeType::Arc { format!("mid {:?}", shape.arc_mid()) } else { format!("centre {:?}", shape.arc_center) };
    format!(
        "{:?} locked {locked} start {:?} end {:?} {geometry} bezier {:?} {:?} poly {:?} layers {:?} width {} style {:?} fill {:?}",
        shape.shape, shape.start, shape.end, shape.bezier_c1, shape.bezier_c2, shape.poly, layers, shape.stroke.width, shape.stroke.style, shape.fill
    )
}

fn check_footprint_keys(fp: &Footprint) -> Vec<String> {
    let mut keys = vec![format!(
        "footprint pos {:?} orient {:?} ref {:?} value {:?} descr {:?} keywords {:?} attributes {} fields {} pads {} drawings {} zones {} groups {} models {}",
        fp.pos, fp.orient, fp.reference(), fp.value(), fp.lib_description, fp.keywords, fp.attributes, fp.fields.len(), fp.pads.len(),
        fp.drawings.len(), fp.zones.len(), fp.groups.len(), fp.models.len()
    )];
    for pad in &fp.pads {
        let ps = &pad.padstack;
        let cu = ps.copper_layer(F_CU);
        let primitives: Vec<String> = cu.custom_shapes.iter().map(|p| shape_key(&p.shape.base, Lset::EMPTY, false)).collect();
        keys.push(format!(
            "pad {:?} {:?} {:?} {:?} pos {:?} size {:?} orient {:?} delta {:?} offset {:?} drill {:?} {:?} layers {:?} net {} pinfn {:?} pintype {:?} die {} {} \
             margins {} {} {} clearance {} zone {:?} spoke {} {:?} gap {} rr {} chamfer {} {} unconnected {} {} anchor {:?} hull {} primitives {primitives:?}",
            pad.number, pad.attribute, pad.property, cu.shape.shape, pad.pos, cu.shape.size, ps.orientation, cu.shape.trapezoid_delta_size, cu.shape.offset,
            ps.drill.size, ps.drill.shape, ps.layer_set, pad.net.max(0), pad.pin_function, pad.pin_type, pad.pad_to_die_length, pad.pad_to_die_delay,
            ps.solder_mask_margin.unwrap_or(0), ps.solder_paste_margin.unwrap_or(0), ps.solder_paste_margin_ratio.unwrap_or(0.0),
            cu.clearance.unwrap_or(0), cu.zone_connection, cu.thermal_spoke_width.unwrap_or(0), ps.thermal_spoke_angle(F_CU), cu.thermal_gap.unwrap_or(0),
            cu.shape.round_rect_radius_ratio, cu.shape.chamfered_rect_ratio, cu.shape.chamfered_rect_positions, ps.remove_unconnected(), ps.keep_start_end(),
            cu.shape.anchor_shape, ps.custom_shape_in_zone_convexhull
        ));
    }
    for drawing in &fp.drawings {
        match drawing {
            Drawing::Shape(shape) => keys.push(format!("shape {}", shape_key(&shape.base, shape.layer_set(), shape.locked))),
            Drawing::Text(text) => {
                let t = &text.base;
                keys.push(format!(
                    "text locked {} {:?} pos {:?} angle {:?} upright {} layer {:?} visible {} size {:?} thickness {} bold {} italic {} {:?} {:?} mirrored {} font {:?}",
                    text.locked, t.text, t.pos, t.angle, t.keep_upright, text.layer, t.visible, t.size, t.stroke_width, t.bold, t.italic, t.h_align, t.v_align, t.mirrored, t.font_name
                ));
            }
            other => keys.push(format!("drawing type {}", other.kicad_type())),
        }
    }
    for zone in &fp.zones {
        keys.push(format!(
            "zone locked {} net {} priority {} {:?} clearance {} min {} layers {:?} filled {} {:?} hatch {} {} {} {} {} {} {} thermal {} {} corner {:?} {} \
             islands {:?} {} rule {} keepout {} {} {} {} {} name {:?} teardrop {:?} outline {:?}",
            zone.locked, zone.net, zone.priority, zone.pad_connection, zone.clearance, zone.min_thickness, zone.layers, zone.is_filled, zone.fill_mode,
            zone.hatch_thickness, zone.hatch_gap, zone.hatch_orientation, zone.hatch_smoothing_level, zone.hatch_smoothing_value, zone.hatch_border_algorithm,
            zone.hatch_hole_min_area, zone.thermal_gap, zone.thermal_spoke_width, zone.corner_smoothing, zone.corner_radius, zone.island_removal_mode,
            zone.min_island_area, zone.is_rule_area, zone.do_not_allow_zone_fills, zone.do_not_allow_vias, zone.do_not_allow_tracks, zone.do_not_allow_pads,
            zone.do_not_allow_footprints, zone.name, zone.teardrop_type, zone.outline.iter().map(|c| &c.points).collect::<Vec<_>>()
        ));
    }
    keys
}

fn qa_checks(ref_root: &Path) -> Vec<String> {
    let mut failures = Vec::new();
    let dir = ref_root.join("qa/data/pcbnew/plugins/cadstar");
    let library = dir.join("lib/footprint-with-thermal-pad.cpa");
    match pcb_io::load_library(&library, &mut WxLog::default()) {
        Err(e) => failures.push(format!("library load: {}", e.0)),
        Ok(footprints) => {
            let pretty = dir.join("lib/footprint-with-thermal-pad.pretty");
            for footprint in &footprints {
                let expected = pretty.join(format!("{}.kicad_mod", footprint.fpid.item));
                let Ok(expected) = fs::read_to_string(&expected) else {
                    failures.push(format!("library footprint {} has no reference file", footprint.fpid.item));
                    continue;
                };
                let expected = match parse_footprint(&expected) {
                    Ok(expected) => expected,
                    Err(e) => {
                        failures.push(format!("footprint {} reference does not parse: {e:?}", footprint.fpid.item));
                        continue;
                    }
                };
                if footprint.reference() != "REF**" || footprint.value() != footprint.fpid.item {
                    failures.push(format!("footprint {}: reference {:?}, value {:?}", footprint.fpid.item, footprint.reference(), footprint.value()));
                }
                let name = format!("footprint {}", footprint.fpid.item);
                failures.extend(multiset_differences(&name, &check_footprint_keys(&expected), &check_footprint_keys(footprint)));
            }
            if footprints.is_empty() {
                failures.push("library has no footprints".into());
            }
        }
    }
    match pcb_io::load_board(&dir.join("route_offset/revision7_format_no_routewidth.cpa"), &mut WxLog::default()) {
        Err(e) => failures.push(format!("revision 7 load: {e}")),
        Ok(board) => {
            let widths: Vec<i32> = board.tracks.iter().filter_map(|t| if let BoardTrack::Track(t) = t { Some(t.width) } else { None }).collect();
            if widths.is_empty() || widths.iter().any(|w| *w <= 0) {
                failures.push(format!("revision 7 track widths {widths:?}"));
            }
            if !widths.contains(&1_000_000) {
                failures.push("revision 7: no track of 1.0 mm".into());
            }
        }
    }
    failures
}
