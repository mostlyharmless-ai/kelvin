use std::collections::{BTreeMap, BTreeSet};
use std::mem::take;

use rayon::prelude::*;

use super::board::Board;
use super::item::Drawing;
use super::lexer::{Lexer, Tok};
use super::parser::Parser;
use super::track::BoardTrack;

pub(super) const PIECE_BYTES: usize = 256 * 1024;
const PIECES_PER_THREAD: usize = 4;

pub(super) fn is_piece_item(key: &str) -> bool {
    matches!(
        key,
        "gr_arc"
            | "gr_curve"
            | "gr_line"
            | "gr_poly"
            | "gr_circle"
            | "gr_rect"
            | "gr_text"
            | "dimension"
            | "target"
            | "gr_text_box"
            | "image"
            | "table"
            | "barcode"
            | "module"
            | "footprint"
            | "segment"
            | "arc"
            | "via"
            | "point"
            | "zone"
            | "group"
            | "generated"
    )
}

pub(super) struct Resume<'a> {
    pub lexer: Lexer<'a>,
    pub retry: bool,
}

enum Stop {
    Boundary,
    End,
    Barrier,
    Broken,
}

struct Piece<'a> {
    board: Board,
    undefined_layers: BTreeSet<String>,
    lexer: Lexer<'a>,
    stop: Stop,
}

struct Marks {
    lengths: [usize; 8],
    legacy_teardrops: bool,
    undefined_layers: BTreeSet<String>,
}

impl Marks {
    fn of(parser: &Parser) -> Marks {
        let board = parser.board.as_ref().expect("a piece has a board");
        Marks {
            lengths: [
                board.footprints.len(),
                board.drawings.len(),
                board.tracks.len(),
                board.zones.len(),
                board.groups.len(),
                board.generators.len(),
                board.points.len(),
                board.nets.len(),
            ],
            legacy_teardrops: board.legacy_teardrops,
            undefined_layers: parser.undefined_layers.clone(),
        }
    }

    fn restore(self, parser: &mut Parser) {
        parser.undefined_layers = self.undefined_layers;
        let board = parser.board_mut();
        let [footprints, drawings, tracks, zones, groups, generators, points, nets] = self.lengths;
        board.footprints.truncate(footprints);
        board.drawings.truncate(drawings);
        board.tracks.truncate(tracks);
        board.zones.truncate(zones);
        board.groups.truncate(groups);
        board.generators.truncate(generators);
        board.points.truncate(points);
        board.nets.truncate(nets);
        board.legacy_teardrops = self.legacy_teardrops;
    }
}

fn map_pieces<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
    if rayon::current_num_threads() > 1 {
        items.par_iter().map(work).collect()
    } else {
        items.iter().map(work).collect()
    }
}

fn find_newline(hay: &[u8], from: usize) -> Option<usize> {
    const LOW: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let mut at = from;
    while at + 8 <= hay.len() {
        let word = u64::from_le_bytes(hay[at..at + 8].try_into().expect("eight bytes"));
        let x = word ^ (LOW * u64::from(b'\n'));
        let zero = x.wrapping_sub(LOW) & !x & HIGH;
        if zero != 0 {
            return Some(at + (zero.trailing_zeros() / 8) as usize);
        }
        at += 8;
    }
    hay[at..].iter().position(|byte| *byte == b'\n').map(|n| at + n)
}

fn find_line(hay: &[u8], pattern: &[u8]) -> Option<usize> {
    let mut at = 0;
    while let Some(found) = find_newline(hay, at) {
        if hay[found..].starts_with(pattern) {
            return Some(found);
        }
        at = found + 1;
    }
    None
}

fn remap_drawing(drawing: &mut Drawing, remap: &impl Fn(&mut i32)) {
    match drawing {
        Drawing::Shape(shape) => remap(&mut shape.net),
        Drawing::TextBox(textbox) => remap(&mut textbox.net),
        Drawing::Table(table) => table.cells.iter_mut().for_each(|cell| remap(&mut cell.textbox.net)),
        _ => {}
    }
}

fn remap_nets(board: &mut Board, known: usize, codes: &[i32]) {
    let remap = |net: &mut i32| {
        if *net >= known as i32 {
            if let Some(&code) = codes.get(*net as usize - known) {
                *net = code;
            }
        }
    };
    for footprint in &mut board.footprints {
        for pad in &mut footprint.pads {
            remap(&mut pad.net);
            for props in pad.padstack.copper_props.values_mut() {
                props.custom_shapes.iter_mut().for_each(|primitive| remap(&mut primitive.shape.net));
            }
        }
        footprint.drawings.iter_mut().for_each(|drawing| remap_drawing(drawing, &remap));
        footprint.zones.iter_mut().for_each(|zone| remap(&mut zone.net));
    }
    for track in &mut board.tracks {
        match track {
            BoardTrack::Track(track) => remap(&mut track.net),
            BoardTrack::Via(via) => remap(&mut via.net),
        }
    }
    board.drawings.iter_mut().for_each(|drawing| remap_drawing(drawing, &remap));
    board.zones.iter_mut().for_each(|zone| remap(&mut zone.net));
}

impl<'a> Parser<'a> {
    pub(super) fn parse_pieces(&mut self, before: &Lexer<'a>, at_open: &Lexer<'a>, open: usize, piece_bytes: usize) -> Option<Resume<'a>> {
        let src = before.source();
        let line_start = src[..open].iter().rposition(|byte| *byte == b'\n').map_or(0, |n| n + 1);
        let indent = &src[line_start..open];
        if !indent.iter().all(|byte| matches!(byte, b' ' | b'\t')) {
            return None;
        }
        let rest = src.len() - open;
        let count = (rest / piece_bytes).min(rayon::current_num_threads() * PIECES_PER_THREAD);
        if count < 2 {
            return None;
        }
        let pattern: Vec<u8> = [b"\n".as_slice(), indent, b"("].concat();
        let probes: Vec<usize> = (1..count).map(|k| open + rest * k / count).collect();
        let found = map_pieces(&probes, |&from| find_line(&src[from..], &pattern).map(|found| from + found + pattern.len() - 1));
        let mut starts = vec![open];
        for (&from, found) in probes.iter().zip(found) {
            if from <= *starts.last().expect("the first piece starts at the open parenthesis") {
                continue;
            }
            let Some(start) = found else { break };
            starts.push(start);
        }
        if starts.len() < 2 {
            return None;
        }
        let open_line = at_open.line();
        let seed = self.piece_seed();
        let known = seed.nets.len();
        let jobs: Vec<usize> = (0..starts.len()).collect();
        let template = &*self;
        let pieces = map_pieces(&jobs, |&k| {
            let mut lexer = before.clone();
            if k > 0 {
                lexer.resume_after_right(starts[k], open_line, (open, starts[k]), starts[k] - indent.len());
            }
            template.parse_piece(lexer, starts.get(k + 1).copied(), seed.clone())
        });
        Some(self.join_pieces(pieces, known))
    }

    fn piece_seed(&mut self) -> Board {
        let board = self.board_mut();
        let footprints = take(&mut board.footprints);
        let drawings = take(&mut board.drawings);
        let tracks = take(&mut board.tracks);
        let zones = take(&mut board.zones);
        let groups = take(&mut board.groups);
        let generators = take(&mut board.generators);
        let points = take(&mut board.points);
        let markers = take(&mut board.markers);
        let embedded_files = std::mem::replace(&mut board.embedded_files, super::embedded::EmbeddedFiles::new());
        let seed = board.clone();
        board.footprints = footprints;
        board.drawings = drawings;
        board.tracks = tracks;
        board.zones = zones;
        board.groups = groups;
        board.generators = generators;
        board.points = points;
        board.markers = markers;
        board.embedded_files = embedded_files;
        seed
    }

    fn parse_piece(&self, lexer: Lexer<'a>, end: Option<usize>, board: Board) -> Piece<'a> {
        let known = board.nets.len();
        let mut parser = Parser {
            lx: lexer,
            required_version: self.required_version,
            too_recent: self.too_recent,
            layer_indices: self.layer_indices.clone(),
            layer_masks: self.layer_masks.clone(),
            net_codes: self.net_codes.clone(),
            net_index: self.net_index.clone(),
            undefined_layers: BTreeSet::new(),
            board: Some(board),
            piece_nets: Some(known),
            unsure: false,
        };
        let mut properties = BTreeMap::new();
        let mut net_classes = BTreeSet::new();
        let stop = loop {
            let before = parser.lx.clone();
            let marks = Marks::of(&parser);
            if let Some(stop) = parser.parse_piece_item(end, &mut properties, &mut net_classes) {
                marks.restore(&mut parser);
                parser.lx = before;
                break stop;
            }
        };
        Piece {
            board: parser.board.take().expect("a piece has a board"),
            undefined_layers: parser.undefined_layers,
            lexer: parser.lx,
            stop,
        }
    }

    fn parse_piece_item(&mut self, end: Option<usize>, properties: &mut BTreeMap<String, String>, net_classes: &mut BTreeSet<String>) -> Option<Stop> {
        match self.next() {
            Ok(Tok::Right) => return Some(Stop::End),
            Ok(Tok::Left) => {}
            _ => return Some(Stop::Broken),
        }
        if let Some(end) = end {
            let open = self.lx.cur_start();
            if open == end {
                return Some(Stop::Boundary);
            }
            if open > end {
                return Some(Stop::Broken);
            }
        }
        if self.next().is_err() || self.lx.cur_tok() != Tok::Symbol {
            return Some(Stop::Broken);
        }
        let key = self.keyword();
        if !is_piece_item(&key) {
            return Some(Stop::Barrier);
        }
        let version = self.required_version;
        if self.parse_board_item(&key, properties, net_classes).is_err() || self.unsure || self.required_version != version {
            return Some(Stop::Broken);
        }
        None
    }

    fn join_pieces(&mut self, pieces: Vec<Piece<'a>>, known: usize) -> Resume<'a> {
        let board = self.board_mut();
        board.footprints.reserve(pieces.iter().map(|piece| piece.board.footprints.len()).sum());
        board.drawings.reserve(pieces.iter().map(|piece| piece.board.drawings.len()).sum());
        board.tracks.reserve(pieces.iter().map(|piece| piece.board.tracks.len()).sum());
        board.zones.reserve(pieces.iter().map(|piece| piece.board.zones.len()).sum());
        for mut piece in pieces {
            let codes: Vec<i32> = piece.board.nets[known..].iter().map(|name| self.find_or_add_net(name)).collect();
            if codes.iter().enumerate().any(|(i, &code)| code != (known + i) as i32) {
                remap_nets(&mut piece.board, known, &codes);
            }
            self.undefined_layers.append(&mut piece.undefined_layers);
            let board = self.board_mut();
            board.footprints.append(&mut piece.board.footprints);
            board.drawings.append(&mut piece.board.drawings);
            board.tracks.append(&mut piece.board.tracks);
            board.zones.append(&mut piece.board.zones);
            board.groups.append(&mut piece.board.groups);
            board.generators.append(&mut piece.board.generators);
            board.points.append(&mut piece.board.points);
            board.legacy_teardrops |= piece.board.legacy_teardrops;
            match piece.stop {
                Stop::Boundary => {}
                Stop::Barrier => return Resume { lexer: piece.lexer, retry: true },
                Stop::End | Stop::Broken => return Resume { lexer: piece.lexer, retry: false },
            }
        }
        unreachable!("the last piece runs to the end of the board or stops before it")
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;
    use std::hash::{DefaultHasher, Hasher};
    use std::path::PathBuf;

    use super::super::board::Board;
    use super::super::{parse_board_from, write_board};
    use super::PIECE_BYTES;

    const QA_BOARDS: [&str; 20] = [
        "issue21482/issue21482",
        "issue22475/issue22475",
        "issue8909",
        "issue3812",
        "issue6284",
        "issue5093",
        "issue14559",
        "issue11814",
        "stonehenge",
        "issue7325",
        "issue22826/issue22826",
        "issue5102",
        "issue6039",
        "issue23515/issue23515",
        "issue25101",
        "reverse_via",
        "issue832",
        "issue14549",
        "connect/connect",
        "api_kitchen_sink",
    ];

    struct Hashing {
        hasher: DefaultHasher,
        kiids: Vec<String>,
        in_kiid: bool,
    }

    impl Write for Hashing {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            if self.in_kiid {
                match text.strip_prefix(')') {
                    Some(_) => self.in_kiid = false,
                    None => self.kiids.last_mut().expect("a Kiid is open").push_str(text),
                }
                return Ok(());
            }
            self.hasher.write(text.as_bytes());
            if text.ends_with("Kiid(") {
                self.in_kiid = true;
                self.kiids.push(String::new());
            }
            Ok(())
        }
    }

    struct Digest {
        text: String,
        nets: Vec<String>,
        items: u64,
        kiids: Vec<String>,
    }

    fn mask_uuids(text: &str) -> String {
        let mut masked = text.to_string();
        let mut from = 0;
        while let Some(found) = masked[from..].find("(uuid \"") {
            let start = from + found + 7;
            let end = (start + 36).min(masked.len());
            if masked.is_char_boundary(end) {
                masked.replace_range(start..end, &"x".repeat(end - start));
            }
            from = end;
        }
        masked
    }

    fn digest(board: &Board) -> Digest {
        let items = (&board.footprints, &board.drawings, &board.tracks, &board.zones, &board.groups, &board.generators, &board.points, board.legacy_teardrops);
        let mut hashing = Hashing { hasher: DefaultHasher::new(), kiids: Vec::new(), in_kiid: false };
        write!(hashing, "{items:?}").expect("a hash takes every byte");
        Digest { text: mask_uuids(&write_board(board)), nets: board.nets.clone(), items: hashing.hasher.finish(), kiids: hashing.kiids }
    }

    fn same(serial: &Digest, again: &Digest, pieces: &Digest) -> bool {
        (serial.text == pieces.text || serial.text != again.text)
            && serial.nets == pieces.nets
            && serial.items == pieces.items
            && serial.kiids.len() == pieces.kiids.len()
            && serial.kiids.iter().zip(&again.kiids).zip(&pieces.kiids).all(|((first, second), piece)| first != second || first == piece)
    }

    fn corpus_boards() -> Vec<PathBuf> {
        let reference = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew");
        let mut paths: Vec<PathBuf> = QA_BOARDS.iter().map(|name| reference.join(format!("{name}.kicad_pcb"))).collect();
        for folder in std::fs::read_dir(crate::test_ref::reference("kicad/demos")).expect("the demos are read").flatten() {
            for file in std::fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                if file.path().extension().is_some_and(|extension| extension == "kicad_pcb") {
                    paths.push(file.path());
                }
            }
        }
        paths
    }

    fn read(path: &PathBuf) -> String {
        String::from_utf8_lossy(&std::fs::read(path).unwrap_or_else(|_| panic!("{} is readable", path.display()))).into_owned()
    }

    fn assert_same(text: &str, name: &str) {
        let parse = |piece_bytes| parse_board_from(text, Board::default(), piece_bytes).map(|board| digest(&board));
        let (serial, again) = (parse(0), parse(0));
        for piece_bytes in [PIECE_BYTES, 4096] {
            let equal = match (&serial, &again, parse(piece_bytes)) {
                (Ok(serial), Ok(again), Ok(pieces)) => same(serial, again, &pieces),
                (Err(serial), _, Err(pieces)) => *serial == pieces,
                _ => false,
            };
            assert!(equal, "{name}: the parse in pieces of {piece_bytes} bytes differs from the serial parse");
        }
    }

    #[test]
    #[ignore = "release: piece parse equals serial parse on every corpus board"]
    fn piece_parse_equals_serial_parse() {
        let paths = corpus_boards();
        assert!(paths.len() >= QA_BOARDS.len());
        for path in &paths {
            let text = read(path);
            assert_same(&text, &path.display().to_string());
            let middle = text.len() / 2 + text[text.len() / 2..].find("(xy ").unwrap_or(0);
            let broken = format!("{}(xq {}", &text[..middle], &text[middle + 4..]);
            assert_same(&broken, &format!("{} with a broken token", path.display()));
        }
    }

    #[test]
    #[ignore = "release: broken board reports serial parse line and offset at every piece size"]
    fn a_broken_board_reports_the_line_and_offset_of_the_serial_parse_in_any_piece_size() {
        for path in corpus_boards().iter().filter(|path| std::fs::metadata(path).is_ok_and(|meta| meta.len() > 200_000)).take(6) {
            let text = read(path);
            for tenth in 1..10 {
                let from = text.len() * tenth / 10;
                let Some(found) = text[from..].find("(xy ") else { continue };
                let at = from + found;
                let breakages = [
                    format!("{}(xq {}", &text[..at], &text[at + 4..]),
                    format!("{}\"{}", &text[..at], &text[at..]),
                    format!("{}){}", &text[..at], &text[at..]),
                    format!("{}{}", &text[..at], &text[at + 1..]),
                    format!("{}\n\n(zz\n{}", &text[..at], &text[at..]),
                ];
                for (kind, broken) in breakages.iter().enumerate() {
                    let serial = parse_board_from(broken, Board::default(), 0).map(|board| digest(&board));
                    for piece_bytes in [PIECE_BYTES, 4096] {
                        let pieces = parse_board_from(broken, Board::default(), piece_bytes).map(|board| digest(&board));
                        match (&serial, &pieces) {
                            (Err(serial), Err(pieces)) => assert_eq!(serial, pieces, "{} breakage {kind} at {at}, pieces of {piece_bytes}", path.display()),
                            (Ok(_), Ok(_)) => {}
                            _ => panic!("{} breakage {kind} at {at}: one parse failed and the other did not", path.display()),
                        }
                    }
                }
            }
        }
    }

    fn slow_nm(text: &str) -> Option<i32> {
        let limit = f64::from(i32::MAX - 10);
        super::super::lexer::from_chars(text).map(|value| super::super::units::ki_round((value * super::super::units::IU_PER_MM).clamp(-limit, limit)))
    }

    #[test]
    #[ignore = "release: fast number parser equals double parser on every corpus number and edge cases"]
    fn the_fast_number_parser_equals_the_double_parser_on_every_corpus_number_and_on_edge_cases() {
        use super::super::lexer::parse_nm_fast;
        let (mut numbers, mut fast) = (0usize, 0usize);
        let mut check = |token: &str| {
            numbers += 1;
            if let Some(units) = parse_nm_fast(token.as_bytes()) {
                fast += 1;
                assert_eq!(Some(units), slow_nm(token), "{token}");
            }
        };
        for path in corpus_boards() {
            for token in read(&path).split(|c: char| c.is_ascii_whitespace() || matches!(c, '(' | ')' | '"')).filter(|token| token.bytes().next().is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'+'))) {
                check(token);
            }
        }
        for token in ["0", "-0", "0.0", "-0.0", "0.29", "-0.000001", "199.999999", "2146.999999", "2147", "2147.0", "-2146.999999", "0.1234565", "0.0000001", "1e-3", "1E3", "nan", "inf", "-inf", "+1", "1.", ".5", "-.5", "00001", "0001.5", "9999", "-9999.999999", "1.5e3", "--1", "1.2.3", "", "-", "."] {
            check(token);
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..2_000_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let whole = (state % 2200) as i32 * if state >> 60 & 1 == 1 { -1 } else { 1 };
            let places = (state >> 20) as usize % 8;
            let fraction = state >> 30;
            let digits = format!("{fraction:020}");
            check(&if places == 0 { format!("{whole}") } else { format!("{whole}.{}", &digits[20 - places..]) });
        }
        assert!(fast * 10 > numbers * 7, "the fast parser took {fast} of {numbers}");
    }

    #[test]
    fn piece_parse_runs_in_a_scoped_thread_of_a_rayon_task() {
        let text = read(&corpus_boards()[0]);
        let (board, _) = rayon::join(|| std::thread::scope(|scope| scope.spawn(|| parse_board_from(&text, Board::default(), 4096)).join().expect("the parse thread ends")), || ());
        assert!(board.is_ok());
    }
}
