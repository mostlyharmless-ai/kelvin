// Port of KiCad 10.0.8 qa/tests/pcbnew/test_teardrop_uuid.cpp and qa/tests/pcbnew/test_teardrop_shorts.cpp.

use std::path::PathBuf;

use crate::geom::shape::ErrorLoc;
use crate::geom::shape_poly_set::ShapePolySet;
use crate::kiid::Kiid;
use crate::pcb::design_settings::BoardDesignSettings;
use crate::pcb::drc::geometry::zone_outline_poly_set;
use crate::pcb::layer::F_CU;
use crate::pcb::units::mm_to_iu;
use crate::pcb::teardrop::update_teardrops;
use crate::pcb::zone_fill::{fill_board_zones, with_board_rules, FillReport};
use crate::project::project_file::ProjectFile;

#[test]
fn combine_track_and_pad_uuids() {
    let (track, pad) = (Kiid::random(), Kiid::random());
    let teardrop = Kiid::combine(&track, &pad);
    assert_ne!(teardrop, track);
    assert_ne!(teardrop, pad);
    assert_eq!(teardrop, Kiid::combine(&track, &pad));
}

#[test]
fn mask_uuid_is_incremented_from_teardrop_uuid() {
    let (track, pad) = (Kiid::random(), Kiid::random());
    let teardrop = Kiid::combine(&track, &pad);
    let mut mask = Kiid::combine(&track, &pad);
    mask.increment();
    assert_ne!(mask, teardrop);
    let mut mask_again = Kiid::combine(&track, &pad);
    mask_again.increment();
    assert_eq!(mask, mask_again);
}

#[test]
fn different_tracks_produce_different_teardrop_uuids() {
    let (first, second, pad) = (Kiid::random(), Kiid::random(), Kiid::random());
    assert_ne!(Kiid::combine(&first, &pad), Kiid::combine(&second, &pad));
    assert_eq!(Kiid::combine(&first, &pad), Kiid::combine(&first, &pad));
}

#[test]
fn no_teardrop_on_zone_connected_thermal_pad() {
    let root = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"));
    let path = root.join("kicad/qa/data/pcbnew/teardrop_qfn_thermal_pad_zone.kicad_pcb");
    let text = std::fs::read_to_string(&path).expect("the board exists");
    let mut board = crate::pcb::parse_board(&text).expect("the board parses");
    fill_board_zones(&mut board, &path);
    let project = std::fs::read_to_string(path.with_extension("kicad_pro")).ok().and_then(|text| ProjectFile::parse(&text).ok());
    with_board_rules(&mut board, &path, |board, rules| {
        update_teardrops(board, rules);
        FillReport { refill_converged: true, refused: Vec::new() }
    });

    let max_error = BoardDesignSettings::load(project.as_ref(), &board).max_error;
    let exposed = board
        .footprints
        .iter()
        .filter(|footprint| footprint.reference() == "U2")
        .flat_map(|footprint| footprint.pads.iter())
        .filter(|pad| pad.number == "33" && pad.padstack.copper_layer(F_CU).shape.size.x > mm_to_iu(3.0))
        .last()
        .expect("U2 has the exposed pad");
    let mut pad_poly = ShapePolySet::new();
    exposed.transform_shape_to_polygon(&mut pad_poly, F_CU, 0, max_error, ErrorLoc::Inside, max_error);

    let on_pad = board
        .zones
        .iter()
        .filter(|zone| zone.is_teardrop_area() && zone.first_layer() == F_CU)
        .filter(|zone| {
            let mut overlap = zone_outline_poly_set(zone);
            overlap.boolean_intersection(&pad_poly);
            !overlap.is_empty()
        })
        .count();
    assert_eq!(on_pad, 0);
}
