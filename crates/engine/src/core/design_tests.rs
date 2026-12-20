use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::{LiveConnectivity, board_connectivity};

#[test]
#[ignore = "release: spawns rayon workers and threads over a corpus board; deadlock-prone code"]
fn a_ratsnest_rebuild_needs_no_global_rayon_worker_while_every_worker_waits_on_it() {
    let path = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pcb");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut board = Arc::new(crate::pcb::parse_board(&std::fs::read_to_string(path).unwrap()).unwrap());
        let (data, stale) = board_connectivity(&mut board);
        let mut live = LiveConnectivity::new(data);
        let workers = rayon::current_num_threads();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let arrived = Arc::new(AtomicUsize::new(0));
        let shared: Arc<OnceLock<LiveConnectivity>> = Arc::new(OnceLock::new());
        let (done, finished) = std::sync::mpsc::channel();
        for _ in 0..workers {
            let (gate, arrived, shared, done) = (gate.clone(), arrived.clone(), shared.clone(), done.clone());
            rayon::spawn(move || {
                arrived.fetch_add(1, Ordering::SeqCst);
                let (open, opened) = &*gate;
                drop(opened.wait_while(open.lock().unwrap(), |open| !*open).unwrap());
                shared.get().expect("the test shares the connectivity before it opens the gate").get();
                done.send(()).unwrap();
            });
        }
        while arrived.load(Ordering::SeqCst) < workers {
            std::thread::yield_now();
        }
        live.rebuild_ratsnest_later(board, stale);
        assert!(shared.set(live).is_ok());
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        for _ in 0..workers {
            finished.recv().unwrap();
        }
        sender.send(()).unwrap();
    });
    assert!(receiver.recv_timeout(std::time::Duration::from_secs(120)).is_ok(), "the ratsnest thread waits for a rayon worker while every worker waits on the connectivity");
}

#[test]
fn a_reader_with_a_budget_does_not_join_a_rebuild_that_another_reader_waits_for() {
    let path = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pcb");
    let mut board = Arc::new(crate::pcb::parse_board(&std::fs::read_to_string(path).unwrap()).unwrap());
    let (data, _) = board_connectivity(&mut board);
    let mut live = LiveConnectivity::new(data);
    let (release, wait) = std::sync::mpsc::channel::<()>();
    live.compute_later(board, move |data, _| {
        let _ = wait.recv_timeout(std::time::Duration::from_secs(120));
        data
    });
    let live = Arc::new(live);
    let patient = live.clone();
    let patient = std::thread::spawn(move || {
        patient.get();
    });
    while live.computing.lock().unwrap().is_some() {
        std::thread::yield_now();
    }
    let (answer, answered) = std::sync::mpsc::channel();
    let hurried = live.clone();
    let hurried = std::thread::spawn(move || {
        answer.send(hurried.within(std::time::Duration::from_millis(1)).is_some()).unwrap();
    });
    let early = answered.recv_timeout(std::time::Duration::from_secs(20));
    release.send(()).unwrap();
    patient.join().unwrap();
    hurried.join().unwrap();
    assert_eq!(early, Ok(false), "the reader with a budget gives up while the rebuild runs");
    assert!(live.within(std::time::Duration::ZERO).is_some(), "the published result is read without a wait");
}

#[test]
#[ignore = "release: worker panic must not poison connectivity reads; corpus board plus forced panic"]
fn a_ratsnest_worker_panic_gives_the_connectivity_of_a_healthy_worker() {
    let path = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pcb");
    let mut parsed = crate::pcb::parse_board(&std::fs::read_to_string(path).unwrap()).unwrap();
    parsed.tracks = Default::default();
    let mut board = Arc::new(parsed);
    let connectivity = |live: &LiveConnectivity| (live.get().unconnected_edges(), live.get().net_count(), live.get().node_count(-1));

    let (data, stale) = board_connectivity(&mut board);
    let mut healthy = LiveConnectivity::new(data);
    healthy.rebuild_ratsnest_later(board.clone(), stale);
    let want = connectivity(&healthy);
    assert!(!want.0.is_empty(), "a board without tracks has unrouted connections");

    let (data, stale) = board_connectivity(&mut board);
    let mut broken = LiveConnectivity::new(data);
    broken.compute_later(board.clone(), |_, _| panic!("the ratsnest worker fails on purpose"));
    assert_eq!(connectivity(&broken), want);
    assert_eq!(connectivity(&broken), want, "a second read answers too");

    broken.rebuild_ratsnest_later(board.clone(), stale);
    assert_eq!(connectivity(&broken), want, "the next rebuild runs on the replaced connectivity");
}
