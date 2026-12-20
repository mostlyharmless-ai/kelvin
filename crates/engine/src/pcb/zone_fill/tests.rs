// Port of KiCad 10.0.8 qa/tests/pcbnew/test_zone_filler.cpp.

use std::path::PathBuf;

use crate::libeval::drc_rule::DrcConstraintType;

use super::super::drc::job::DrcBoard;
use super::super::expr::item::ItemId;
use super::super::layer::{F_CU, IN1_CU};
use super::super::units::mm_to_iu;

fn qa_board(name: &str) -> DrcBoard {
    let root = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"));
    let path = root.join("kicad/qa/data/pcbnew").join(format!("{name}.kicad_pcb"));
    DrcBoard::load(&path).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn zone_by_net(drc: &DrcBoard, net_name: &str) -> ItemId {
    let net = drc.board.nets.iter().position(|name| name == net_name).expect("the net exists") as i32;
    let index = drc.board.zones.iter().position(|zone| zone.net == net).expect("a zone has the net");
    ItemId::Zone(index as u32)
}

#[test]
fn zone_layer_specific_rules() {
    let mut drc = qa_board("issue23339_zone_layer_rules");
    drc.rebuild_connectivity();
    let (hv, lv) = (zone_by_net(&drc, "HV_NET"), zone_by_net(&drc, "LV_NET"));
    let board = drc.expr_board();
    let engine = drc.engine(&board);
    let outer = engine.eval_rules(&board, DrcConstraintType::Clearance, Some(hv), Some(lv), F_CU);
    assert_eq!(outer.value.min(), mm_to_iu(4.6));
    let inner = engine.eval_rules(&board, DrcConstraintType::Clearance, Some(hv), Some(lv), IN1_CU);
    assert_eq!(inner.value.min(), mm_to_iu(2.3));
}

mod incremental {
    use std::path::PathBuf;

    use super::super::super::board::Board;
    use super::super::super::track::BoardTrack;
    use super::super::{fill_all_zones, with_board_rules, FillRules, Memo};
    use crate::geom::V2;

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound.max(1) as u64) as usize
        }

        fn delta(&mut self) -> i32 {
            (self.next() % 2_400_001) as i32 - 1_200_000
        }
    }

    fn board_path(name: &str) -> PathBuf {
        let root = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"));
        root.join("kicad/qa/data/pcbnew").join(format!("{name}.kicad_pcb"))
    }

    fn load(path: &PathBuf) -> Board {
        crate::pcb::parse_board(&std::fs::read_to_string(path).expect("the board exists")).expect("the board parses")
    }

    fn edit(board: &mut Board, random: &mut Random) {
        let shift = V2::new(random.delta(), random.delta());
        match random.below(10) {
            0 | 1 => {
                let at = random.below(board.tracks.len());
                if let BoardTrack::Track(track) = &mut board.tracks[at] {
                    track.start = track.start + shift;
                    track.end = track.end + shift;
                    if let Some(mid) = &mut track.mid {
                        *mid = *mid + shift;
                    }
                }
            }
            2 => {
                let at = random.below(board.tracks.len());
                board.tracks.remove(at);
            }
            3 => {
                let at = random.below(board.tracks.len());
                if let BoardTrack::Track(track) = board.tracks[at].clone() {
                    let mut copy = track;
                    copy.uuid = crate::kiid::Kiid::random();
                    copy.start = copy.start + shift;
                    copy.end = copy.end + shift;
                    copy.mid = None;
                    board.tracks.push(BoardTrack::Track(copy));
                }
            }
            4 => {
                let at = random.below(board.footprints.len());
                let moved = board.footprints[at].pos + shift;
                board.footprints[at].pos = moved;
            }
            5 => {
                let at = random.below(board.tracks.len());
                if let BoardTrack::Track(track) = &mut board.tracks[at] {
                    track.width = (track.width + shift.x / 8).max(100_000);
                }
            }
            6 => {
                let at = random.below(board.zones.len());
                board.zones[at].min_thickness = (board.zones[at].min_thickness + shift.x / 16).max(100_000);
            }
            7 => {
                let at = random.below(board.zones.len());
                board.zones[at].clearance = (board.zones[at].clearance + shift.x / 16).max(0);
            }
            8 => {
                let at = random.below(board.tracks.len());
                let other = random.below(board.tracks.len());
                if let BoardTrack::Track(from) = board.tracks[other].clone()
                    && let BoardTrack::Track(track) = &mut board.tracks[at]
                {
                    track.net = from.net;
                }
            }
            _ => {
                let at = random.below(board.zones.len());
                board.zones[at].priority = random.below(4) as u32;
            }
        }
    }

    fn fill_with(board: &mut Board, path: &PathBuf, memo: Option<&Memo>) {
        with_board_rules(board, path, |board, rules| fill_all_zones(board, &FillRules { memo, ..*rules }));
    }

    fn assert_same_fills(left: &Board, right: &Board, what: &str) {
        assert_eq!(left.zones.len(), right.zones.len(), "{what}");
        for (index, (a, b)) in left.zones.iter().zip(&right.zones).enumerate() {
            assert_eq!(a.fills, b.fills, "{what}: the fill of zone {index} differs");
            assert_eq!(a.is_filled, b.is_filled, "{what}: zone {index}");
        }
    }

    #[test]
    #[ignore = "release: random-edit memo differential over 3 corpus boards and 8 rounds"]
    fn a_memoized_refill_after_random_edits_equals_a_refill_without_the_memo() {
        let memo = Memo::new(crate::geom::memo::DEFAULT_BUDGET_BYTES, 1);
        let mut undone_hits = 0;
        for name in ["zone_filler", "notched_zones", "teardrop_qfn_thermal_pad_zone"] {
            let path = board_path(name);
            let base = load(&path);
            if base.zones.is_empty() || base.tracks.is_empty() || base.footprints.is_empty() {
                continue;
            }
            let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ name.len() as u64);
            let mut seed = base.clone();
            fill_with(&mut seed, &path, Some(&memo));
            let mut plain = base.clone();
            fill_with(&mut plain, &path, None);
            assert_same_fills(&seed, &plain, &format!("{name}: the first memoized fill"));
            for round in 0..8 {
                let mut edited = base.clone();
                for _ in 0..=round % 4 {
                    edit(&mut edited, &mut random);
                }
                let mut memoized = edited.clone();
                fill_with(&mut memoized, &path, Some(&memo));
                let mut whole = edited.clone();
                fill_with(&mut whole, &path, None);
                assert_same_fills(&memoized, &whole, &format!("{name} round {round}"));
                let before = memo.stats().0;
                let mut undone = base.clone();
                fill_with(&mut undone, &path, Some(&memo));
                assert_same_fills(&undone, &plain, &format!("{name} round {round}: after the undo"));
                undone_hits += memo.stats().0 - before;
            }
        }
        assert!(undone_hits > 0, "the refill after an undo found nothing in the memo");
        let (hits, _) = memo.stats();
        assert!(hits > 0);
        assert!(memo.size().1 <= memo.budget());
    }
    #[test]
    fn the_connectivity_triangulation_of_an_unchanged_fill_comes_from_the_fill_memo() {
        use crate::pcb::connectivity::algo::{zone_fill_poly_set, ZoneTriangulations};
        let path = board_path("zone_filler");
        let mut board = load(&path);
        fill_with(&mut board, &path, None);
        let (zone, layer) = board.zones.iter().enumerate().find_map(|(at, zone)| zone.fills.iter().find(|(_, fill)| !fill.outlines.is_empty()).map(|(&layer, _)| (at, layer))).expect("a filled zone");
        let memo = std::sync::Arc::new(Memo::new(crate::geom::memo::DEFAULT_BUDGET_BYTES, 1));
        let triangles = |board: &mut Board, with: bool| {
            board.zone_triangulations = ZoneTriangulations::default();
            if with {
                board.zone_triangulations.fill_memo = std::sync::Arc::downgrade(&memo);
            }
            let poly = zone_fill_poly_set(board, zone, layer);
            (0..poly.triangulated_poly_count()).map(|at| format!("{:?}", poly.triangulated_polygon(at as i32))).collect::<Vec<_>>()
        };
        let plain = triangles(&mut board, false);
        assert!(!plain.is_empty());
        assert_eq!(triangles(&mut board, true), plain);
        let before = memo.stats().0;
        assert_eq!(triangles(&mut board, true), plain);
        assert_eq!(memo.stats().0, before + 1);
    }

    #[cfg(feature = "kernel-oracle")]
    #[test]
    fn the_oracle_kernel_agrees_on_every_clipper_call_of_a_fill() {
        use crate::geom::kernel_diff;
        kernel_diff::turn_on();
        let before = kernel_diff::report();
        for name in ["zone_filler", "notched_zones", "teardrop_qfn_thermal_pad_zone"] {
            let path = board_path(name);
            let mut board = load(&path);
            fill_with(&mut board, &path, None);
        }
        let after = kernel_diff::report();
        assert!(after.boolean_calls > before.boolean_calls && after.offset_calls > before.offset_calls);
        assert_eq!(after.mismatches, before.mismatches, "{:?}", after.first_mismatches);
    }
}

const FILL_ON_ONE_RAYON_THREAD: &str = "KELVIN_FILL_ON_ONE_RAYON_THREAD";

#[test]
fn a_fill_that_runs_on_the_only_global_rayon_worker_finishes_instead_of_hanging() {
    use super::{fill_all_zones, with_board_rules};
    use std::time::{Duration, Instant};

    if std::env::var_os(FILL_ON_ONE_RAYON_THREAD).is_some() {
        let path = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pcb");
        let mut board = crate::pcb::parse_board(&std::fs::read_to_string(&path).expect("the board exists")).expect("the board parses");
        rayon::join(|| with_board_rules(&mut board, &path, |board, rules| fill_all_zones(board, rules)), || ());
        assert!(board.zones.iter().any(|zone| zone.is_filled));
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary has a path"))
        .args(["--exact", "pcb::zone_fill::tests::a_fill_that_runs_on_the_only_global_rayon_worker_finishes_instead_of_hanging", "--nocapture"])
        .env(FILL_ON_ONE_RAYON_THREAD, "1")
        .env("RAYON_NUM_THREADS", "1")
        .spawn()
        .expect("the test binary starts again");
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the child can be polled") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the fill hung for 120 s on one rayon thread");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "the fill on one rayon thread failed: {status}");
}
