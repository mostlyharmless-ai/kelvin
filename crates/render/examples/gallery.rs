use kelvin_engine::geom::V2;
use kelvin_render::{Camera, Corners, Emphasis, LayerStyle, Scene, Shape, render_png};

const MM: i32 = 1_000_000;

fn shapes(scene: &mut Scene, origin: V2, unit: i32) {
    let at = |x: i32, y: i32| V2::new(origin.x + x * unit / 10, origin.y + y * unit / 10);
    let front = scene.add_layer(LayerStyle { color: [0.86, 0.26, 0.24], opacity: 0.85, visible: true });
    let back = scene.add_layer(LayerStyle { color: [0.30, 0.62, 0.92], opacity: 0.6, visible: true });
    let silk = scene.add_layer(LayerStyle { color: [0.95, 0.90, 0.55], opacity: 1.0, visible: true });
    let w = unit / 10;
    scene.insert(front, &Shape::Segment { a: at(0, 0), b: at(120, 0), width: 4 * w });
    scene.insert(front, &Shape::Segment { a: at(20, -20), b: at(60, 30), width: 4 * w });
    scene.insert(front, &Shape::Segment { a: at(70, 30), b: at(110, -20), width: w });
    scene.insert(front, &Shape::Arc { center: at(170, 0), radius: 25 * unit / 10, start: at(195, 0), end: at(170, 25), width: 3 * w });
    scene.insert(front, &Shape::Arc { center: at(170, 0), radius: 15 * unit / 10, start: at(185, 0), end: at(170, -15), width: 2 * w });
    scene.insert(front, &Shape::Circle { center: at(230, 0), radius: 20 * unit / 10 });
    scene.insert(front, &Shape::Ring { center: at(280, 0), radius: 18 * unit / 10, width: 6 * w });
    scene.insert(front, &Shape::Rect { center: at(0, 70), size: at(30, 20) - origin, rotation: 0.0 });
    scene.insert(front, &Shape::Rect { center: at(50, 70), size: at(30, 20) - origin, rotation: 0.5 });
    scene.insert(front, &Shape::RoundRect { center: at(100, 70), size: at(36, 24) - origin, radius: 6 * unit / 10, rotation: 1.5707963267948966 });
    scene.insert(front, &Shape::Oval { center: at(150, 70), size: at(40, 18) - origin, rotation: -0.4 });
    scene.insert(
        front,
        &Shape::ChamferRect {
            center: at(200, 70),
            size: at(36, 36) - origin,
            chamfer: 10 * unit / 10,
            corners: Corners::TOP_LEFT | Corners::BOTTOM_RIGHT,
            radius: 6 * unit / 10,
            rotation: 0.0,
        },
    );
    scene.insert(
        front,
        &Shape::Polygon {
            outline: vec![at(240, 50), at(300, 50), at(300, 110), at(270, 90), at(240, 110)],
            holes: vec![vec![at(255, 60), at(285, 60), at(285, 80), at(255, 80)]],
        },
    );
    scene.insert(front, &Shape::Polyline { points: vec![at(0, 130), at(40, 150), at(80, 130), at(120, 150)], width: 2 * w });
    let lit = scene.insert(front, &Shape::Segment { a: at(150, 140), b: at(300, 140), width: 6 * w });
    scene.set_emphasis(lit, Emphasis::Highlight);
    let dim = scene.insert(front, &Shape::Segment { a: at(150, 160), b: at(300, 160), width: 6 * w });
    scene.set_emphasis(dim, Emphasis::Dim);
    scene.insert(back, &Shape::Polygon { outline: vec![at(-20, 40), at(320, 40), at(320, 120), at(-20, 120)], holes: vec![] });
    scene.insert(back, &Shape::Segment { a: at(140, -40), b: at(140, 180), width: 20 * w });
    for i in 0..12 {
        let x = 10 + i * 25;
        scene.insert(silk, &Shape::Segment { a: at(x, 185), b: at(x + 20, 185), width: (i + 1) * w / 8 });
    }
    scene.insert(silk, &Shape::Polygon {
        outline: vec![at(0, 200), at(40, 200), at(40, 210), at(20, 210), at(20, 220), at(40, 220), at(40, 230), at(0, 230), at(0, 220), at(10, 220), at(10, 210), at(0, 210)],
        holes: vec![],
    });
    let star: Vec<V2> = (0..10)
        .map(|k| {
            let angle = std::f64::consts::PI * f64::from(k) / 5.0;
            let r = if k % 2 == 0 { 20.0 } else { 8.0 };
            at(250 + (r * angle.sin()) as i32, 215 - (r * angle.cos()) as i32)
        })
        .collect();
    scene.insert(silk, &Shape::Polygon { outline: star, holes: vec![] });
}

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "snaps/canvas".into()));
    std::fs::create_dir_all(&out).expect("snapshot directory");
    let mut scene = Scene::new([0.07, 0.08, 0.10]);
    shapes(&mut scene, V2::new(0, 0), MM);
    let tenth = MM / 10;
    let fit = Camera::fit(V2::new(-25 * tenth, -45 * tenth), V2::new(325 * tenth, 235 * tenth), (800, 640), 16.0);
    std::fs::write(out.join("gallery-1x.png"), render_png(&scene, &fit, (800, 640))).unwrap();
    let double = Camera { pixels_per_nm: fit.pixels_per_nm * 2.0, ..fit };
    std::fs::write(out.join("gallery-2x.png"), render_png(&scene, &double, (1600, 1280))).unwrap();
    let close = Camera { center: [f64::from(170 * tenth), 0.0], pixels_per_nm: fit.pixels_per_nm * 8.0 };
    std::fs::write(out.join("gallery-close.png"), render_png(&scene, &close, (800, 640))).unwrap();

    let far = V2::new(1_900_000_000, -1_900_000_000);
    let mut remote = Scene::new([0.07, 0.08, 0.10]);
    shapes(&mut remote, far, 10);
    let layer = kelvin_render::LayerId(0);
    remote.insert(layer, &Shape::Segment { a: V2::new(far.x - 1_000_000_000, far.y + 175), b: V2::new(far.x + 1_000, far.y + 175), width: 6 });
    remote.insert(layer, &Shape::Ring { center: V2::new(far.x + 150, far.y + 400_000_000), radius: 400_000_000 - 200, width: 8 });
    let tiny = Camera::fit(V2::new(far.x - 25, far.y - 45), V2::new(far.x + 325, far.y + 235), (800, 640), 16.0);
    std::fs::write(out.join("far-tiny.png"), render_png(&remote, &tiny, (800, 640))).unwrap();
    for (i, shift) in [0.0, 0.3, 0.6].iter().enumerate() {
        let shifted = Camera { center: [tiny.center[0] + shift, tiny.center[1] + shift], ..tiny };
        std::fs::write(out.join(format!("far-tiny-shift{i}.png")), render_png(&remote, &shifted, (800, 640))).unwrap();
    }
    println!("pixels per nm at far zoom: {:.3}", tiny.pixels_per_nm);
}
