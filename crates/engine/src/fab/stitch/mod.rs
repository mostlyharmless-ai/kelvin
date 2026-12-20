mod candidates;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use crate::geom::V2;
use crate::geom::shape_poly_set::ShapePolySet;
use crate::kiid::Kiid;
use crate::libeval::drc_rule::Severity;
use crate::pcb::board::Board;
use crate::pcb::design_settings::BoardDesignSettings;
use crate::pcb::drc::code::DrcCode;
use crate::pcb::drc::geometry::zone_outline_poly_set;
use crate::pcb::drc::report::Violation;
use crate::pcb::layer::{Lset, F_CU};
use crate::pcb::net_settings::NetSettings;
use crate::pcb::track::{BoardTrack, Via};
use crate::pcb::zone_fill::{fill_board_zones_with_progress, fill_board_zones_without_teardrops_with_progress};
use crate::progress_reporter::ProgressReporter;
use crate::project::project_file::ProjectFile;

use super::checks::{Examined, Rules};
use super::FabError;
use candidates::Obstacles;

pub const DEFAULT_SPACING: i32 = 2_000_000;
const DEFAULT_SIZE: (i32, i32) = (600_000, 300_000);
const OFFSET_MARGIN: i32 = 250_000;
const BLAME_MARGIN: i32 = 1_000_000;
const GAP_SHIFTS: [i32; 5] = [0, -500_000, 500_000, -1_000_000, 1_000_000];
pub const MAX_ROUNDS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Along {
    Edge,
    Zone(Kiid),
}

pub struct Request {
    pub net: i32,
    pub along: Along,
    pub spacing: i32,
    pub offset: Option<i32>,
    pub size: Option<(i32, i32)>,
    pub fill_gaps: bool,
}

pub struct Setting<'a> {
    pub path: &'a Path,
    pub project: Option<&'a ProjectFile>,
    pub rules: Option<&'a str>,
    pub rules_file: &'a str,
    pub teardrops: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Counts {
    pub candidates: usize,
    pub no_room: usize,
    pub removed_by_drc: usize,
    pub removed_for: BTreeMap<&'static str, usize>,
    pub rounds: usize,
    pub gave_up: bool,
    pub violations_before: usize,
    pub violations_after: usize,
}

pub struct Stitched {
    pub vias: Vec<Via>,
    pub filled: Option<Board>,
    pub counts: Counts,
    pub diameter: i32,
    pub drill: i32,
    pub offset: i32,
    pub refused: Vec<Kiid>,
}

pub fn zone_for(board: &Board, net: Option<&str>, zone: Option<Kiid>) -> Result<(i32, Kiid), FabError> {
    let pours = board.zones.iter().filter(|zone| !zone.is_rule_area && !zone.is_teardrop_area());
    let matching: Vec<_> = pours.filter(|found| zone.is_none_or(|id| found.uuid == id) && net.is_none_or(|net| board.net_name(found.net) == net)).collect();
    match matching.as_slice() {
        [only] => Ok((only.net, only.uuid)),
        [] => Err(FabError::Invalid("no copper zone matches the net and zone given".to_string())),
        several => {
            let listed: Vec<String> = several.iter().map(|zone| format!("{} ({}{})", zone.uuid, board.net_name(zone.net), if zone.name.is_empty() { String::new() } else { format!(", {}", zone.name) })).collect();
            Err(FabError::Invalid(format!("several zones match, name one with its uuid: {}", listed.join(", "))))
        }
    }
}

pub fn net_code(board: &Board, name: &str) -> Result<i32, FabError> {
    (1..board.nets.len() as i32).find(|&net| board.net_name(net) == name).ok_or_else(|| FabError::Invalid(format!("the board has no net {name:?}")))
}

fn class_size(nets: &NetSettings, name: &str) -> (i32, i32) {
    let effective = nets.effective_net_class(name);
    let default = &nets.default_net_class;
    let pick = |own: &crate::pcb::netclass::Param, fallback: &crate::pcb::netclass::Param, constant: i32| own.value.or(fallback.value).unwrap_or(constant);
    (pick(&effective.via_diameter, &default.via_diameter, DEFAULT_SIZE.0), pick(&effective.via_drill, &default.via_drill, DEFAULT_SIZE.1))
}

fn within_board_minimums(design: &BoardDesignSettings, (diameter, drill): (i32, i32)) -> (i32, i32) {
    let drill = drill.max(design.min_through_drill);
    (diameter.max(design.vias_min_size).max(drill + 2 * design.vias_min_annular_width), drill)
}

fn meets_minimums(design: &BoardDesignSettings, size: (i32, i32)) -> bool {
    within_board_minimums(design, size) == size
}

fn predefined_via_sizes(board: &Board, project: Option<&ProjectFile>) -> Vec<(i32, i32)> {
    let listed: Vec<(i32, i32)> = match project {
        Some(project) => project.board_design_settings().via_dimensions.iter().map(|size| ((size.diameter * 1e6).round() as i32, (size.drill * 1e6).round() as i32)).collect(),
        None => board.legacy.via_dimensions.clone(),
    };
    listed.into_iter().filter(|&(diameter, drill)| diameter > 0 && drill > 0).collect()
}

fn default_size(design: &BoardDesignSettings, class: (i32, i32), predefined: &[(i32, i32)]) -> (i32, i32) {
    if meets_minimums(design, class) {
        return class;
    }
    predefined.iter().copied().find(|&size| meets_minimums(design, size)).unwrap_or_else(|| within_board_minimums(design, class))
}

fn refill(board: &mut Board, setting: &Setting) -> Vec<Kiid> {
    let fill = if setting.teardrops { fill_board_zones_with_progress } else { fill_board_zones_without_teardrops_with_progress };
    fill(board, setting.path, setting.project, &ProgressReporter::new(1), setting.rules, setting.rules_file).refused
}

pub(crate) fn violations(board: &Board, setting: &Setting) -> Vec<Violation> {
    let mut checked = board.clone();
    crate::pcb::text_vars::set_project(&mut checked, setting.path);
    checked.synchronize_properties();
    let mut examined = Examined::new(setting.path, checked, setting.project.cloned());
    let found = examined.run(Rules::Text(setting.rules, setting.rules_file), true);
    found.into_iter().filter(|violation| !violation.excluded && violation.severity(&examined.board.design) != Severity::Ignore).collect()
}

fn with_vias(board: &Board, vias: &[Via], setting: &Setting) -> Board {
    let mut stitched = board.clone();
    stitched.tracks.extend(vias.iter().cloned().map(BoardTrack::Via));
    refill(&mut stitched, setting);
    stitched
}

fn key(violation: &Violation) -> (DrcCode, Vec<Kiid>) {
    let mut items = violation.items.clone();
    items.sort();
    (violation.code, items)
}

pub(crate) fn caused<'a>(before: &[Violation], after: &'a [Violation], added: &HashSet<Kiid>) -> Vec<&'a Violation> {
    let involves = |violation: &Violation| violation.items.iter().any(|item| added.contains(item));
    let mut allowed: BTreeMap<DrcCode, usize> = BTreeMap::new();
    let mut known: BTreeMap<(DrcCode, Vec<Kiid>), usize> = BTreeMap::new();
    for violation in before {
        *allowed.entry(violation.code).or_default() += 1;
        *known.entry(key(violation)).or_default() += 1;
    }
    let mut counted: BTreeMap<DrcCode, usize> = BTreeMap::new();
    let mut unknown: BTreeMap<DrcCode, Vec<&Violation>> = BTreeMap::new();
    let mut caused: Vec<&Violation> = Vec::new();
    for violation in after {
        if involves(violation) {
            caused.push(violation);
            continue;
        }
        *counted.entry(violation.code).or_default() += 1;
        match known.get_mut(&key(violation)) {
            Some(left) if *left > 0 => *left -= 1,
            _ => unknown.entry(violation.code).or_default().push(violation),
        }
    }
    for (code, count) in counted {
        let excess = count.saturating_sub(allowed.get(&code).copied().unwrap_or(0));
        caused.extend(unknown.get(&code).into_iter().flatten().take(excess));
    }
    caused
}

fn blamed(vias: &[Via], caused: &[&Violation], reach: i32) -> BTreeSet<usize> {
    let mut blamed = BTreeSet::new();
    let mut far = Vec::new();
    for violation in caused {
        let involved: Vec<usize> = vias.iter().enumerate().filter(|(_, via)| violation.items.contains(&via.uuid)).map(|(index, _)| index).collect();
        if !involved.is_empty() {
            blamed.extend(involved);
            continue;
        }
        let distance = |via: &Via| f64::from(via.pos.x - violation.position.x).hypot(f64::from(via.pos.y - violation.position.y));
        let Some(nearest) = (0..vias.len()).min_by(|&a, &b| distance(&vias[a]).total_cmp(&distance(&vias[b]))) else { continue };
        if distance(&vias[nearest]) <= f64::from(reach) {
            blamed.insert(nearest);
        } else {
            far.push(nearest);
        }
    }
    if blamed.is_empty() {
        blamed.extend(far);
    }
    blamed
}

fn settle<T>(vias: &mut Vec<Via>, before: &[Violation], reach: i32, counts: &mut Counts, mut first: Option<(T, Vec<Violation>)>, mut examine: impl FnMut(&[Via]) -> (T, Vec<Violation>)) -> Option<T> {
    while !vias.is_empty() {
        counts.rounds += 1;
        let (candidate, after) = first.take().unwrap_or_else(|| examine(vias));
        let added: HashSet<Kiid> = vias.iter().map(|via| via.uuid).collect();
        let found = caused(before, &after, &added);
        let mut remove = blamed(vias, &found, reach);
        for violation in &found {
            *counts.removed_for.entry(violation.code.settings_key()).or_default() += 1;
        }
        if remove.is_empty() {
            counts.violations_after = after.len();
            return Some(candidate);
        }
        if counts.rounds >= MAX_ROUNDS {
            counts.gave_up = true;
            counts.removed_by_drc += vias.len();
            vias.clear();
            break;
        }
        counts.removed_by_drc += remove.len();
        while let Some(index) = remove.pop_last() {
            vias.remove(index);
        }
    }
    None
}

fn through_via(at: V2, net: i32, diameter: i32, drill: i32) -> Via {
    let mut via = Via::new();
    via.pos = at;
    via.net = net;
    via.is_free = true;
    via.padstack.copper_layer_mut(F_CU).shape.size = V2::new(diameter, diameter);
    via.padstack.drill.size = V2::new(drill, drill);
    via
}

struct Shaped {
    diameter: i32,
    drill: i32,
    offset: i32,
    area: ShapePolySet,
    design: BoardDesignSettings,
    nets: NetSettings,
}

impl Shaped {
    fn of(board: &Board, setting: &Setting, request: &Request) -> Result<Shaped, FabError> {
        let design = BoardDesignSettings::load(setting.project, board);
        let nets = NetSettings::load(setting.project, &board.legacy);
        let (diameter, drill) = request.size.unwrap_or_else(|| default_size(&design, class_size(&nets, board.net_name(request.net)), &predefined_via_sizes(board, setting.project)));
        if drill <= 0 || diameter <= drill {
            return Err(FabError::Invalid(format!("a via of diameter {diameter} nm needs a smaller drill than {drill} nm")));
        }
        if request.spacing < diameter {
            return Err(FabError::Invalid(format!("the spacing of {} nm is less than the via diameter of {diameter} nm", request.spacing)));
        }
        if board.copper_layer_count < 2 {
            return Err(FabError::Invalid("a board with one copper layer takes no stitching vias".to_string()));
        }
        let poured = board
            .zones
            .iter()
            .chain(board.footprints.iter().flat_map(|footprint| &footprint.zones))
            .filter(|zone| !zone.is_rule_area && !zone.is_teardrop_area() && zone.net == request.net)
            .fold(Lset::EMPTY, |all, zone| all.or(zone.layers.and(Lset::all_cu_mask(board.copper_layer_count))));
        if poured.seq().len() < 2 {
            return Err(FabError::Invalid(format!("net {:?} has copper zones on fewer than two layers: a stitching via would connect nothing", board.net_name(request.net))));
        }
        let (offset, area) = match request.along {
            Along::Edge => {
                let (closed, outline) = crate::pcb::board_outline::board_polygon_outlines(board, false);
                if !closed {
                    return Err(FabError::Invalid("the board outline is not closed".to_string()));
                }
                (request.offset.unwrap_or(design.copper_edge_clearance.max(0) + diameter / 2 + OFFSET_MARGIN), outline)
            }
            Along::Zone(id) => {
                let zone = board.zones.iter().find(|zone| zone.uuid == id).ok_or_else(|| FabError::Invalid(format!("the board has no zone {id}")))?;
                if zone.net != request.net {
                    return Err(FabError::Invalid(format!("zone {id} is on net {:?}", board.net_name(zone.net))));
                }
                let mut area = zone_outline_poly_set(zone);
                let (closed, outline) = crate::pcb::board_outline::board_polygon_outlines(board, false);
                if closed {
                    area.boolean_intersection(&outline);
                }
                (request.offset.unwrap_or(diameter / 2 + OFFSET_MARGIN), area)
            }
        };
        Ok(Shaped { diameter, drill, offset, area, design, nets })
    }

    fn places(&self, board: &Board, request: &Request) -> (Vec<(V2, bool)>, i32) {
        let rules = candidates::Rules { board, design: &self.design, nets: &self.nets, net: request.net, diameter: self.diameter, drill: self.drill };
        let clearance = rules.own_clearance();
        let mut obstacles = Obstacles::new(rules);
        let places = candidates::along(&self.area, self.offset, request.spacing, self.design.max_error);
        let mut places: Vec<(V2, bool)> = places.into_iter().map(|place| (place, obstacles.accept(place))).collect();
        if request.fill_gaps {
            let apart = f64::from(request.spacing) * 0.8;
            let mut held: Vec<V2> = places.iter().filter(|(_, fits)| *fits).map(|(place, _)| *place).collect();
            let nearest_offset = self.design.copper_edge_clearance.max(0) + self.diameter / 2;
            for shift in GAP_SHIFTS {
                let offset = self.offset + shift;
                if offset < nearest_offset {
                    continue;
                }
                for place in candidates::along(&self.area, offset, (request.spacing / 8).max(100_000), self.design.max_error) {
                    let clear = held.iter().all(|other| f64::from(other.x - place.x).hypot(f64::from(other.y - place.y)) >= apart);
                    if clear && obstacles.accept(place) {
                        held.push(place);
                        places.push((place, true));
                    }
                }
            }
        }
        (places, clearance)
    }
}

pub struct Plan {
    pub places: Vec<(V2, bool)>,
    pub diameter: i32,
    pub drill: i32,
    pub offset: i32,
    pub clearance: i32,
}

pub fn plan(board: &Board, setting: &Setting, request: &Request) -> Result<Plan, FabError> {
    let sized = Shaped::of(board, setting, request)?;
    let (places, clearance) = sized.places(board, request);
    Ok(Plan { places, diameter: sized.diameter, drill: sized.drill, offset: sized.offset, clearance })
}

pub fn stitch(board: &Board, setting: &Setting, request: &Request) -> Result<Stitched, FabError> {
    let sized = Shaped::of(board, setting, request)?;
    let (diameter, drill, offset) = (sized.diameter, sized.drill, sized.offset);
    let mut original = board.clone();
    let refused = refill(&mut original, setting);
    let (places, _) = sized.places(&original, request);
    let mut vias: Vec<Via> = places.iter().filter(|(_, fits)| *fits).map(|&(place, _)| through_via(place, request.net, diameter, drill)).collect();
    let mut counts = Counts { candidates: places.len(), no_room: places.len() - vias.len(), ..Counts::default() };
    let examine = |vias: &[Via]| {
        let candidate = with_vias(&original, vias, setting);
        let found = violations(&candidate, setting);
        (candidate, found)
    };
    let (before, first) = rayon::join(|| violations(&original, setting), || (!vias.is_empty()).then(|| examine(&vias)));
    counts.violations_before = before.len();
    counts.violations_after = before.len();
    let filled = settle(&mut vias, &before, diameter + BLAME_MARGIN, &mut counts, first, examine);
    Ok(Stitched { vias, filled, counts, diameter, drill, offset, refused })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcb::drc::report::MarkerLayer;

    fn placed(at: i32) -> Via {
        through_via(V2::new(at, 0), 1, 450_000, 200_000)
    }

    fn at(code: DrcCode, items: Vec<Kiid>, x: i32) -> Violation {
        Violation::new(code, items, V2::new(x, 0), MarkerLayer::Board(F_CU))
    }

    #[test]
    fn a_violation_far_from_every_via_waits_while_a_closer_cause_is_removed() {
        let vias = [placed(0), placed(50_000_000)];
        let own = at(DrcCode::Clearance, vec![vias[0].uuid], 0);
        let far = at(DrcCode::UnconnectedItems, vec![Kiid::random()], 100_000_000);
        let beside = at(DrcCode::StarvedThermal, vec![Kiid::random()], 50_900_000);
        assert_eq!(blamed(&vias, &[&own, &far], 1_450_000), BTreeSet::from([0]));
        assert_eq!(blamed(&vias, &[&far], 1_450_000), BTreeSet::from([1]));
        assert_eq!(blamed(&vias, &[&own, &beside], 1_450_000), BTreeSet::from([0, 1]));
    }

    fn corpus_default_size(demo: &str, name: &str, minimum_diameter: Option<i32>) -> (i32, i32) {
        let dir = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos").join(demo);
        let engine = crate::core::Engine::open(&dir.join(format!("{name}.kicad_pcb"))).unwrap();
        let project = ProjectFile::parse(&std::fs::read_to_string(dir.join(format!("{name}.kicad_pro"))).unwrap()).unwrap();
        let board = engine.design().pcb();
        let mut design = BoardDesignSettings::load(Some(&project), board);
        if let Some(minimum) = minimum_diameter {
            design.vias_min_size = minimum;
        }
        let class = class_size(&NetSettings::load(Some(&project), &board.legacy), "GND");
        default_size(&design, class, &predefined_via_sizes(board, Some(&project)))
    }

    #[test]
    #[ignore = "release: default via size meets board minimums on corpus boards"]
    fn a_default_via_below_the_board_minimums_gives_way_to_the_first_predefined_size_that_meets_them() {
        assert_eq!(corpus_default_size("multichannel", "multichannel_mixer", None), (1_500_000, 600_000));
        assert_eq!(corpus_default_size("pic_programmer", "pic_programmer", None), (1_600_000, 600_000));
        assert_eq!(corpus_default_size("stickhub", "StickHub", None), (500_000, 300_000));
        assert_eq!(corpus_default_size("stickhub", "StickHub", Some(550_000)), (600_000, 400_000));
        assert_eq!(corpus_default_size("stickhub", "StickHub", Some(700_000)), (700_000, 300_000));
    }

    #[test]
    fn stitching_gives_up_after_a_fixed_number_of_rounds_and_places_nothing() {
        let mut vias: Vec<Via> = (0..40).map(|index| placed(index * 2_000_000)).collect();
        let mut counts = Counts::default();
        let mut checks = 0;
        let kept = settle(&mut vias, &[], 1_450_000, &mut counts, None, |_| {
            checks += 1;
            ((), vec![at(DrcCode::UnconnectedItems, vec![Kiid::random()], -500_000_000)])
        });
        assert!(kept.is_none() && vias.is_empty() && counts.gave_up);
        assert_eq!((checks, counts.rounds, counts.removed_by_drc), (MAX_ROUNDS, MAX_ROUNDS, 40));
        assert_eq!(counts.removed_for, BTreeMap::from([("unconnected_items", MAX_ROUNDS)]));
    }

    #[test]
    fn only_violations_beyond_the_ones_already_there_are_caused() {
        let (old, ours, other) = (Kiid::random(), Kiid::random(), Kiid::random());
        let violation = |code, item| Violation::new(code, vec![item], V2::default(), MarkerLayer::Board(F_CU));
        let before = [violation(DrcCode::Clearance, old)];
        let added = HashSet::from([ours]);
        let same = [violation(DrcCode::Clearance, other)];
        assert!(caused(&before, &same, &added).is_empty());
        let worse = [violation(DrcCode::Clearance, old), violation(DrcCode::Clearance, other), violation(DrcCode::DanglingVia, ours)];
        let found: Vec<Vec<Kiid>> = caused(&before, &worse, &added).iter().map(|violation| violation.items.clone()).collect();
        assert_eq!(found, [vec![ours], vec![other]]);
    }
}
