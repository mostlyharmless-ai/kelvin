// Port of KiCad 10.0.8 qa/tests/pcbnew/test_zone_filler.cpp (BasicZoneFills, RegressionNetTie, RegressionCoincidentPadClearance, NotchedZones, RegressionZoneFillTests, RegressionSliverZoneFillTests, RegressionTeardropFill, RegressionZoneClearanceWithIterativeRefill (both modes), RegressionZonePriorityIsolatedIslands, RegressionViaFlashingUnreachableZone, RegressionViaZoneNetShort, HatchZoneThermalConnectivity, RegressionShallowArcZoneFill, RegressionIterativeRefillRespectsKeepouts, RegressionTHPadInnerLayerFlashing, RegressionThermalReliefAnnularRing45, RegressionRoundRectTeardropGeometry, RegressionTeardropSpike, RegressionTeardropCustomPadAnchor, RegressionTeardropArcAnchor, OvalPadTeardropGeometry, LargeCircleTeardropGeometry, ZoneViaNetClearance, RegressionZoneFillMinWidthAfterKnockout, RegressionSameNetOverlappingZones, RegressionDiffNetOverlappingZones, RegressionThermalReliefsToNowhere, OffCenterTeardropSymmetry, ElongatedPadTeardropContainment, TwoSegmentAngledTeardropNoSelfIntersection, OffCenterTwoSegmentTeardropNoSpike, MultiTrackSharedInsideJunctionNoSelfIntersection, CloseViaShortRadialTrackTeardrop, RegressionKeepoutBoundaryMissingFill, RegressionNonCopperZoneKeepoutIslands, RegressionCascadingIslandRefill, IterativeRefillConvergenceLimit, RegressionZoneFillNarrowBridge, RegressionIterativeRefillFullWidthBridge, RegressionHatchedZonePriorityRefill, SameNetBorderIdenticalAcrossFillModes, RegressionSameNetMergeAroundHigherPriorityZone, RegressionSameNetZoneFillScheduler, RegressionHatchBorderAroundOverlap, RegressionSameNetTouchingZonesCorner, RegressionIterativeRefillKeepsClearanceHoles, RegressionApiSubsetFillPanelized, ZoneFillDependencyKnockoutMargin, HatchZoneViaConnectionRespectsSetting, HatchZoneFullViaStaysConnected, CrossingTrackTeardropOnViaStaysOnTrack, CrossingTrackTeardropOnPadStaysOnTrack).

use crate::geom::shape_poly_set::ShapePolySet;

use crate::libeval::drc_rule::Severity;

use super::super::layer::{B_CU, F_CU};
use super::super::teardrop::update_teardrops;
use super::super::zone_fill::{fill, with_board_rules, FillReport, FillRules};
use crate::geom::corner_strategy::CornerStrategy;
use crate::geom::shape::ARC_HIGH_DEF;
use super::super::track::BoardTrack;
use super::geometry::zone_outline_poly_set;
use super::job::DrcBoard;
use crate::pcb::units::mm_to_iu;
use super::code::DrcCode;
use super::tests::{fill_zones, fill_zones_with, qa_board, run};

fn zone_fill_leaves_no_violation(name: &str, code: DrcCode) {
    let mut drc = qa_board(name);
    fill_zones(&mut drc);
    drc.design.set_severity(code, Severity::Error);
    let violations = run(&mut drc);
    let found = violations.iter().filter(|violation| violation.code == code).count();
    assert_eq!(found, 0, "{name}");
}

macro_rules! regression_zone_fill {
    ($($test:ident: $board:literal),* $(,)?) => {
        $(#[test]
        fn $test() {
            zone_fill_leaves_no_violation($board, DrcCode::Clearance);
        })*
    };
}

regression_zone_fill! {
    regression_zone_fill_issue18: "issue18",
    regression_zone_fill_issue2568: "issue2568",
    regression_zone_fill_issue3812: "issue3812",
    regression_zone_fill_issue5102: "issue5102",
    regression_zone_fill_issue5313: "issue5313",
    regression_zone_fill_issue5320: "issue5320",
    regression_zone_fill_issue5567: "issue5567",
    regression_zone_fill_issue5830: "issue5830",
    regression_zone_fill_issue6039: "issue6039",
    regression_zone_fill_issue6260: "issue6260",
    regression_zone_fill_issue6284: "issue6284",
    regression_zone_fill_issue7086: "issue7086",
    regression_zone_fill_issue14294: "issue14294",
    regression_zone_fill_fill_bad: "fill_bad",
}

#[test]
fn hatch_zone_thermal_connectivity() {
    let mut drc = qa_board("hatch_thermal_connectivity/hatch_thermal_connectivity");
    fill_zones(&mut drc);
    drc.rebuild_connectivity();
    assert_eq!(drc.connectivity.unconnected_count(false), 0);
}

fn update_board_teardrops(drc: &mut DrcBoard) {
    let path = std::path::absolute(&drc.path).expect("a test board path is absolute");
    with_board_rules(&mut drc.board, &path, |board, rules| {
        update_teardrops(board, rules);
        FillReport { refill_converged: true, refused: Vec::new() }
    });
}

fn teardrop_zones(drc: &DrcBoard) -> Vec<usize> {
    (0..drc.board.zones.len()).filter(|&index| drc.board.zones[index].is_teardrop_area()).collect()
}

#[test]
fn iterative_refill_convergence_limit() {
    let mut drc = qa_board("zone_refill_convergence_limit");
    let path = std::path::absolute(&drc.path).expect("a test board path is absolute");
    let report = with_board_rules(&mut drc.board, &path, super::super::zone_fill::fill_all_zones);
    assert!(!report.refill_converged, "the iterative refill should hit its iteration limit on this board");
}

#[test]
fn regression_same_net_zone_fill_scheduler() {
    let mut drc = qa_board("issue24758/issue24758");
    let mut first_area = None;
    for pass in 0..4 {
        fill_zones(&mut drc);
        let mut merged = ShapePolySet::new();
        for zone in drc.board.zones.iter().filter(|zone| !zone.is_rule_area && zone.fills.contains_key(&F_CU)) {
            merged.boolean_add(&zone.fill_poly_set(F_CU));
        }
        assert!(merged.area() > 0.0, "Fill pass {pass} produced no copper.");
        assert_eq!(*first_area.get_or_insert(merged.area()), merged.area(), "Fill pass {pass} differs from pass 0.");
    }
}

#[test]
fn regression_api_subset_fill_panelized() {
    let mut drc = qa_board("issue24643/issue24643");
    let to_fill: Vec<u32> = drc
        .board
        .zones
        .iter()
        .enumerate()
        .filter(|(_, zone)| !zone.is_rule_area && zone.layers.contains(B_CU) && !zone.is_filled)
        .map(|(index, _)| index as u32)
        .collect();
    assert!(!to_fill.is_empty(), "Expected at least one unfilled B.Cu zone to exercise the API path.");
    let path = std::path::absolute(&drc.path).expect("a test board path is absolute");
    with_board_rules(&mut drc.board, &path, |board, rules| crate::pcb::zone_fill::fill(board, rules, &to_fill));
    for index in to_fill {
        assert!(drc.board.zones[index as usize].is_filled, "zone {index} was not filled");
    }
}

fn zone_text(net: &str, priority: u32, points: &[(i64, i64)]) -> String {
    let points: String = points.iter().map(|(x, y)| format!("(xy {} {}) ", *x as f64 / 1e6, *y as f64 / 1e6)).collect();
    format!("(zone (net \"{net}\") (layer \"F.Cu\") (uuid \"{}\") (hatch edge 0.5) (priority {priority}) (min_thickness 0.25) (fill yes) (polygon (pts {points})))
", crate::kiid::Kiid::random())
}

#[test]
fn zone_fill_dependency_knockout_margin() {
    let clearance = mm_to_iu(2.0) as i64;
    let extra_margin = mm_to_iu(0.0005) as i64;
    let max_error = mm_to_iu(0.005) as i64;
    let separation = clearance + extra_margin + max_error / 2;
    let ax = mm_to_iu(100.0) as i64 + separation;
    let mm = |value: f64| mm_to_iu(value) as i64;
    let zone_a = zone_text("NET_A", 0, &[(ax, 0), (ax + mm(2.0), 0), (ax + mm(2.0), mm(10.0)), (ax, mm(10.0))]);
    let mut points = vec![(mm(1.0), 0), (mm(100.0), 0), (mm(100.0), mm(100.0)), (mm(1.0), mm(100.0))];
    for tooth in 0..1000 {
        let top = mm(100.0) - tooth * mm(0.1);
        points.push((0, top - mm(0.05)));
        points.push((mm(1.0), top - mm(0.1)));
    }
    let zone_b = zone_text("NET_B", 1, &points);
    let source = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew/issue23790");
    let mut project: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(source.join("touching_zones.kicad_pro")).expect("the project exists")).expect("the project parses");
    project["net_settings"]["classes"][0]["clearance"] = serde_json::json!(2.0);
    let dir = crate::test_ref::scratch("knockout-margin");
    let board_text = format!("(kicad_pcb (version 20260206) (generator \"pcbnew\") (generator_version \"10.0\") (general (thickness 1.6)) (paper \"A2\") (layers (0 \"F.Cu\" signal) (2 \"B.Cu\" signal) (25 \"Edge.Cuts\" user)) (setup (pad_to_mask_clearance 0))
{zone_a}{zone_b})
");
    std::fs::write(dir.join("knockout.kicad_pcb"), board_text).expect("the board is written");
    std::fs::write(dir.join("knockout.kicad_pro"), project.to_string()).expect("the project is written");
    let mut drc = DrcBoard::load(&dir.join("knockout.kicad_pcb")).unwrap_or_else(|error| panic!("{error}"));
    fill_zones(&mut drc);
    let _ = std::fs::remove_dir_all(&dir);
    let fill_a = drc.board.zones[0].fill_poly_set(F_CU);
    let fill_b = drc.board.zones[1].fill_poly_set(F_CU);
    assert!(fill_a.outline_count() > 0 && fill_b.outline_count() > 0);
    let mut reach = fill_a.clone_drop_triangulation();
    reach.inflate((clearance + extra_margin + max_error * 3 / 4) as i32, CornerStrategy::RoundAllCorners, ARC_HIGH_DEF, false);
    reach.boolean_intersection(&fill_b);
    assert_eq!(reach.outline_count(), 0, "Lower-priority zone filled before the higher-priority knockout was published; the fill depends on thread scheduling.");
}

fn text_board(name: &str, items: &str) -> DrcBoard {
    let dir = crate::test_ref::scratch(&format!("zone-filler-{name}"));
    let board_text = format!("(kicad_pcb (version 20260206) (generator \"pcbnew\") (generator_version \"10.0\") (general (thickness 1.6)) (paper \"A3\") (layers (0 \"F.Cu\" signal) (2 \"B.Cu\" signal) (25 \"Edge.Cuts\" user)) (setup (pad_to_mask_clearance 0))
{items})
");
    let path = dir.join(format!("{name}.kicad_pcb"));
    std::fs::write(&path, board_text).expect("the board is written");
    let drc = DrcBoard::load(&path).unwrap_or_else(|error| panic!("{error}"));
    let _ = std::fs::remove_dir_all(&dir);
    drc
}

fn gnd_via(x: f64, y: f64, diameter: f64, drill: f64) -> String {
    format!("(via (at {x} {y}) (size {diameter}) (drill {drill}) (layers \"F.Cu\" \"B.Cu\") (net \"GND\") (uuid \"{}\"))
", crate::kiid::Kiid::random())
}

fn gnd_hatch_zone(connect: &str, min_thickness: f64, hatch_gap: f64, hatch_thickness: f64, low: f64, high: f64) -> String {
    format!(
        "(zone (net \"GND\") (layer \"F.Cu\") (uuid \"{}\") (hatch edge 0.5) (connect_pads {connect} (clearance 0.2)) (min_thickness {min_thickness}) (fill yes (mode hatch) (thermal_gap 0.5) (thermal_bridge_width 0.5) (hatch_thickness {hatch_thickness}) (hatch_gap {hatch_gap}) (hatch_orientation 0)) (polygon (pts (xy {low} {low}) (xy {high} {low}) (xy {high} {high}) (xy {low} {high}))))
",
        crate::kiid::Kiid::random()
    )
}

fn total_fill_area(drc: &DrcBoard) -> f64 {
    let fill = drc.board.zones[0].fill_poly_set(F_CU);
    (0..fill.outline_count()).map(|index| fill.coutline(index).area(true).abs()).sum()
}

#[test]
fn a_hatched_zone_whose_hole_grid_does_not_end_keeps_its_fill_and_the_other_zones_are_filled() {
    for hatch_gap in [-0.3, -1.0] {
        let bad = gnd_hatch_zone("yes", 0.2, hatch_gap, 0.3, 1.0, 9.0);
        let bad = bad.trim_end().strip_suffix(')').expect("a zone ends with a parenthesis");
        let bad = format!("{bad} (filled_polygon (layer \"F.Cu\") (pts (xy 2 2) (xy 8 2) (xy 8 8) (xy 2 8))))\n");
        let good = gnd_hatch_zone("yes", 0.2, 0.5, 0.3, 11.0, 19.0);
        let mut drc = text_board("hatch-without-an-end", &format!("{bad}{good}"));
        let kept = drc.board.zones[0].fills.clone();
        assert!(!kept[&F_CU].outlines.is_empty(), "the zone starts with a fill");
        fill_zones(&mut drc);
        assert_eq!(drc.board.zones[0].fills, kept, "gap {hatch_gap}: the previous fill stays");
        assert!(drc.board.zones[1].fills.get(&F_CU).is_some_and(|fill| !fill.outlines.is_empty()), "gap {hatch_gap}: the other zone is filled");
        let path = std::path::absolute(&drc.path).expect("a test board path is absolute");
        let report = with_board_rules(&mut drc.board, &path, |board, rules| fill(board, rules, &[0, 1]));
        assert_eq!(report.refused, [drc.board.zones[0].uuid], "gap {hatch_gap}: the report names the zone");
        let report = with_board_rules(&mut drc.board, &path, |board, rules| fill(board, &FillRules { prototype_zone_fill: true, ..*rules }, &[0, 1]));
        assert_eq!(report.refused, [], "gap {hatch_gap}: a prototype fill hatches no copper zone, so none is refused");
    }
}

#[test]
fn a_negative_hatch_pitch_that_kicad_finishes_gives_the_fill_of_kicad() {
    let cases = [
        ("never", "(pts (xy 1 1) (xy 9 1) (xy 9 9) (xy 1 9))", "8.959191 1.018907;8.995155 1.068407;9 1.099;9 8.901;8.981093 8.959191;8.931593 8.995155;8.901 9;1.099 9;1.040809 8.981093;1.004845 8.931593;1 8.901;1 1.099;1.018907 1.040809;1.068407 1.004845;1.099 1;8.901 1"),
        ("outer", "(pts (xy 15 1) (xy 25 1) (xy 25 9) (xy 15 9))", "24.959191 1.018907;24.995155 1.068407;25 1.099;25 8.901;24.981093 8.959191;24.931593 8.995155;24.901 9;15.099 9;15.040809 8.981093;15.004845 8.931593;15 8.901;15 1.099;15.018907 1.040809;15.068407 1.004845;15.099 1;24.901 1"),
        ("both", "(pts (xy 15 15) (xy 25 15) (xy 25 25) (xy 15 25))", "24.959191 15.018907;24.995155 15.068407;25 15.099;25 24.901;24.981093 24.959191;24.931593 24.995155;24.901 25;15.099 25;15.040809 24.981093;15.004845 24.931593;15 24.901;15 24.701;15.299 24.701;24.701 24.701;24.701 15.299;15.299 15.299;15.299 24.701;15 24.701;15 15.099;15.018907 15.040809;15.068407 15.004845;15.099 15;24.901 15"),
    ];
    for (name, corners, kicad) in cases {
        let zone = format!(
            "(zone (net \"GND\") (layer \"F.Cu\") (uuid \"{}\") (hatch edge 0.5) (connect_pads yes (clearance 0.2)) (min_thickness 0.2) (fill yes (mode hatch) (thermal_gap 0.5) (thermal_bridge_width 0.5) (hatch_thickness 0.3) (hatch_gap -20.3) (hatch_orientation 0)) (polygon {corners}))\n",
            crate::kiid::Kiid::random()
        );
        let mut drc = text_board("hatch-negative-pitch", &zone);
        fill_zones(&mut drc);
        let filled: Vec<Vec<String>> = drc.board.zones[0].fills[&F_CU]
            .outlines
            .iter()
            .map(|outline| outline.points.iter().map(|point| format!("{} {}", f64::from(point.x) / 1e6, f64::from(point.y) / 1e6)).collect())
            .collect();
        let wanted: Vec<String> = kicad.split(';').map(str::to_owned).collect();
        assert_eq!(filled, [wanted], "{name}: the points that kicad-cli 10.0.8 saved");
    }
}

#[test]
fn hatch_zone_via_connection_respects_setting() {
    let via = gnd_via(10.0, 10.0, 2.0, 1.0);
    let area = |connect: &str| {
        let mut drc = text_board("hatch-via-setting", &format!("{via}{}", gnd_hatch_zone(connect, 0.2, 0.5, 0.3, 1.0, 19.0)));
        fill_zones(&mut drc);
        assert!(drc.board.zones[0].fills.contains_key(&F_CU), "Zone should have fill on F.Cu with {connect} connection");
        total_fill_area(&drc)
    };
    let full = area("yes");
    let thermal = area("");
    let threshold = 0.2 * 1e12;
    assert!(thermal > full + threshold, "THERMAL connection fill area ({:.2} sq mm) should be larger than FULL fill area ({:.2} sq mm) by at least 0.2 sq mm (issue 23516).", thermal / 1e12, full / 1e12);
}

#[test]
#[ignore = "release: 64 synthetic fills: FULL-connection via must stay connected (issue24559)"]
fn hatch_zone_full_via_stays_connected() {
    let steps = 8;
    let step = 2.3 / steps as f64;
    let mut isolated = 0;
    for ix in 0..steps {
        for iy in 0..steps {
            let (x, y) = (9.0 + ix as f64 * step, 9.0 + iy as f64 * step);
            let mut drc = text_board("hatch-via-full", &format!("{}{}", gnd_via(x, y, 0.4, 0.2), gnd_hatch_zone("yes", 0.2, 2.0, 0.3, 0.0, 20.0)));
            fill_zones(&mut drc);
            assert!(drc.board.zones[0].fills.contains_key(&F_CU));
            let fill = drc.board.zones[0].fill_poly_set(F_CU);
            if !fill.collide_point(crate::geom::V2::new(mm_to_iu(x), mm_to_iu(y)), mm_to_iu(0.2), None, None) {
                isolated += 1;
            }
        }
    }
    assert_eq!(isolated, 0, "{isolated} of {} FULL-connection via positions were left isolated from the hatch fill (issue 24559).", steps * steps);
}

const TEARDROP_DEFAULTS: &str = "(teardrops (best_length_ratio 0.5) (max_length 1) (best_width_ratio 1) (max_width 2) (curved_edges no) (filter_ratio 0.9) (enabled yes) (allow_two_segments yes) (prefer_zone_connections yes))";

fn check_crossing_track_teardrops_stay_on_copper(name: &str, crossed: &str) {
    let track = format!("(segment (start 0 0) (end 0 20) (width 0.3) (layer \"F.Cu\") (net \"N1\") (uuid \"{}\"))
", crate::kiid::Kiid::random());
    let mut drc = text_board(name, &format!("{track}{crossed}"));
    update_board_teardrops(&mut drc);
    let tolerance = i64::from(drc.design.max_error.max(mm_to_iu(0.001)));
    let (track_half_width, crossed_radius) = (i64::from(mm_to_iu(0.15)), i64::from(mm_to_iu(0.5)));
    let center = (i64::from(mm_to_iu(0.1)), i64::from(mm_to_iu(10.0)));
    let mut teardrops = 0;
    for index in teardrop_zones(&drc) {
        teardrops += 1;
        let outline = zone_outline_poly_set(&drc.board.zones[index]);
        let chain = outline.coutline(0);
        for i in 0..chain.point_count() {
            let point = chain.cpoint(i);
            let on_track = i64::from(point.x).abs() <= track_half_width + tolerance && (-tolerance..=i64::from(mm_to_iu(20.0)) + tolerance).contains(&i64::from(point.y));
            let (dx, dy) = (i64::from(point.x) - center.0, i64::from(point.y) - center.1);
            let on_crossed = ((dx * dx + dy * dy) as f64).sqrt() <= (crossed_radius + tolerance) as f64;
            assert!(on_track || on_crossed, "Teardrop corner ({:.3}, {:.3}) mm lies outside both the track and the crossed item", point.x as f64 / 1e6, point.y as f64 / 1e6);
        }
    }
    assert_eq!(teardrops, 2);
}

#[test]
fn crossing_track_teardrop_on_via_stays_on_track() {
    let via = format!("(via (at 0.1 10) (size 1) (drill 0.3) (layers \"F.Cu\" \"B.Cu\") (net \"N1\") {TEARDROP_DEFAULTS} (uuid \"{}\"))
", crate::kiid::Kiid::random());
    check_crossing_track_teardrops_stay_on_copper("crossing-via", &via);
}

#[test]
fn crossing_track_teardrop_on_pad_stays_on_track() {
    let footprint = format!(
        "(footprint \"X\" (layer \"F.Cu\") (uuid \"{}\") (at 0 0) (pad \"1\" thru_hole circle (at 0.1 10) (size 1 1) (drill 0.3) (layers \"*.Cu\") (net \"N1\") {TEARDROP_DEFAULTS} (uuid \"{}\")))
",
        crate::kiid::Kiid::random(),
        crate::kiid::Kiid::random()
    );
    check_crossing_track_teardrops_stay_on_copper("crossing-pad", &footprint);
}

#[test]
fn basic_zone_fills() {
    let delta = mm_to_iu(0.006);
    let mut drc = qa_board("zone_filler");
    fill_zones(&mut drc);
    let mut oversized_pads = Vec::new();
    for pad in &mut drc.board.footprints[0].pads {
        if matches!(pad.number.as_str(), "2" | "4" | "6") {
            for props in pad.padstack.copper_props.values_mut() {
                props.shape.size = crate::geom::V2::new(props.shape.size.x + delta, props.shape.size.y + delta);
            }
            oversized_pads.push((pad.uuid, pad.number.clone()));
        }
    }
    let (mut arc8, mut arc12) = (None, None);
    let mut arcs = 0;
    for track in &mut drc.board.tracks {
        let BoardTrack::Track(track) = track else { continue };
        if track.mid.is_none() {
            continue;
        }
        arcs += 1;
        if arcs == 8 {
            arc8 = Some(track.uuid);
            track.width += delta + delta;
        } else if arcs == 12 {
            arc12 = Some(track.uuid);
            let shift = crate::geom::V2::new(-delta, -delta);
            track.start = track.start + shift;
            track.end = track.end + shift;
            track.mid = track.mid.map(|mid| mid + shift);
        }
    }
    let violations = run(&mut drc);
    let (mut pad2, mut pad4, mut pad6, mut arc8_error, mut arc12_error, mut other) = (false, false, false, false, false, false);
    let pad_number = |id| oversized_pads.iter().find(|(uuid, _)| *uuid == id).map(|(_, number)| number.as_str());
    for violation in violations.iter().filter(|violation| violation.code == DrcCode::Clearance) {
        let (a, b) = (violation.main_item(), violation.aux_item());
        match (pad_number(a), pad_number(b)) {
            (Some("2"), _) | (None, Some("2")) => pad2 = true,
            (Some("4"), _) | (None, Some("4")) => pad4 = true,
            (Some("6"), _) | (None, Some("6")) => pad6 = true,
            _ if Some(a) == arc8 || Some(b) == arc8 => arc8_error = true,
            _ if Some(a) == arc12 || Some(b) == arc12 => arc12_error = true,
            _ => other = true,
        }
    }
    assert!(pad2 && pad4 && pad6 && arc8_error && arc12_error, "missing clearance errors: pad2 {pad2}, pad4 {pad4}, pad6 {pad6}, arc8 {arc8_error}, arc12 {arc12_error}");
    assert!(!other, "a clearance error arose on an item that was not edited");
}

#[test]
fn same_net_border_identical_across_fill_modes() {
    let mut incremental = qa_board("issue23790/issue23790");
    fill_zones(&mut incremental);
    let mut one_shot = qa_board("issue23790/issue23790");
    fill_zones_with(&mut one_shot, false);

    let incremental_fills: std::collections::BTreeMap<crate::kiid::Kiid, ShapePolySet> = incremental
        .board
        .zones
        .iter()
        .filter(|zone| !zone.is_rule_area && zone.fills.contains_key(&F_CU))
        .map(|zone| (zone.uuid, zone.fill_poly_set(F_CU)))
        .collect();

    let reach = |zone: &super::super::zone::Zone| {
        let mut poly = zone_outline_poly_set(zone);
        poly.clear_arcs();
        poly.inflate(zone.min_thickness, CornerStrategy::RoundAllCorners, ARC_HIGH_DEF, false);
        poly
    };
    let mut checked_zones = 0;
    for zone in one_shot.board.zones.iter().filter(|zone| !zone.is_rule_area && zone.net > 0 && zone.fills.contains_key(&F_CU)) {
        let own = reach(zone);
        let mut band = ShapePolySet::new();
        for other in one_shot.board.zones.iter().filter(|other| other.uuid != zone.uuid && !other.is_rule_area && other.net == zone.net && other.layers.contains(F_CU)) {
            let mut shared = reach(other);
            shared.boolean_intersection(&own);
            band.boolean_add(&shared);
        }
        if band.outline_count() == 0 {
            continue;
        }
        let incremental_fill = incremental_fills.get(&zone.uuid).unwrap_or_else(|| panic!("zone {} is missing from the incremental fill", zone.uuid));
        let mut difference = zone.fill_poly_set(F_CU);
        difference.boolean_xor(incremental_fill);
        difference.boolean_intersection(&band);
        let area_mm2 = difference.area() / (mm_to_iu(1.0) as f64 * mm_to_iu(1.0) as f64);
        assert!(area_mm2 < 0.01, "zone {} (priority {}) fills {area_mm2:.4} mm^2 differently along a shared same-net border", zone.uuid, zone.priority);
        checked_zones += 1;
    }
    assert!(checked_zones >= 3, "expected at least three zones sharing a same-net border, found {checked_zones}");
}
