use super::right_drag_tests::board;
use super::{BOARD, State};


fn scale(rt: &mut rune::Runtime<State>) -> f64 {
    let mut scale = 0.0;
    rt.update(|s: &mut State, _| scale = s.canvases[BOARD].points_per_nm);
    scale
}





#[test]
fn kicad_navigation_zooms_by_the_step_of_the_zoom_speed_setting_and_accelerates_a_second_notch() {
    let (mut rt, at) = board();
    rt.update(|s: &mut State, _| {
        s.ui.habits = super::habits::Habits::KICAD;
        s.ui.common.input_zoom_speed_auto = false;
        s.ui.common.input_zoom_acceleration = false;
        s.ui.common.input_zoom_speed = 4;
    });
    let before = scale(&mut rt);
    rt.wheel_event(rune::WheelEvent::new(0.0, 10.0).at(at.0, at.1));
    rt.frame(1.0 / 60.0);
    let ratio = scale(&mut rt) / before;
    let rotation = if cfg!(target_os = "linux") { 10.0 } else { 30.0 };
    assert!((ratio - (1.0 + rotation * 0.004)).abs() < 1e-6, "ten points are rotation {rotation}, times 0.004 is the step: {ratio}");

    rt.update(|s: &mut State, _| s.ui.common.input_zoom_acceleration = true);
    rt.frame(0.6);
    let before = scale(&mut rt);
    rt.wheel_event(rune::WheelEvent::new(0.0, 10.0).at(at.0, at.1));
    rt.frame(0.0);
    let first = scale(&mut rt) / before;
    rt.wheel_event(rune::WheelEvent::new(0.0, 10.0).at(at.0, at.1));
    rt.frame(0.0);
    let second = scale(&mut rt) / before / first;
    assert!((first - 1.05).abs() < 1e-6, "the first notch of a run is the minimum step: {first}");
    assert!(second > 1.5, "a second notch within the window zooms by 2.05 times the speed over 5: {second}");
}

fn notches(rt: &mut rune::Runtime<State>, at: (f32, f32), deltas: &[f32]) -> f64 {
    let before = scale(rt);
    for &dy in deltas {
        rt.wheel_event(rune::WheelEvent::new(0.0, dy).at(at.0, at.1));
    }
    rt.frame(1.0 / 60.0);
    scale(rt) / before
}

#[test]
fn kelvin_navigation_zooms_one_step_per_line_however_the_scroll_arrives_and_returns_when_reversed() {
    let (mut rt, at) = board();
    let line = kelvin_app::canvas::STEP_POINTS as f32;
    for deltas in [vec![-line], vec![-line / 2.0; 2], vec![-line / 4.0; 4]] {
        let ratio = notches(&mut rt, at, &deltas);
        assert!((ratio - 1.0 / 1.2).abs() < 1e-9, "{deltas:?}: {ratio}");
        let back = notches(&mut rt, at, &[line]);
        assert!((ratio * back - 1.0).abs() < 1e-9, "reversing returns to the starting scale: {back}");
    }
}

#[test]
fn kelvin_navigation_ignores_acceleration_and_scales_with_the_manual_zoom_speed_while_a_pinch_does_not() {
    let (mut rt, at) = board();
    let line = kelvin_app::canvas::STEP_POINTS as f32;
    rt.update(|s: &mut State, _| s.ui.common.input_zoom_acceleration = true);
    let ratio = notches(&mut rt, at, &[line, line]);
    assert!((ratio - 1.44).abs() < 1e-9, "two notches are two steps, no acceleration: {ratio}");
    rt.update(|s: &mut State, _| {
        s.ui.common.input_zoom_speed_auto = false;
        s.ui.common.input_zoom_speed = 10;
    });
    let ratio = notches(&mut rt, at, &[-line]);
    assert!((ratio - 1.0 / 1.44).abs() < 1e-9, "speed 10 is twice the step: {ratio}");
    let before = scale(&mut rt);
    rt.magnify_event(rune::MagnifyEvent::new(0.1).at(at.0, at.1));
    rt.frame(1.0 / 60.0);
    assert!((scale(&mut rt) / before - 1.1).abs() < 1e-6, "a pinch is the finger distance, whatever the zoom speed");
}

#[test]
fn kelvin_navigation_holds_the_point_under_the_pointer_while_zooming() {
    let (mut rt, at) = board();
    let canvas = super::layout_tests::rect_of(&rt, &format!("canvas{}", BOARD));
    let pointer = (at.0 + canvas[2] / 4.0, at.1 - canvas[3] / 4.0);
    let local = [f64::from(pointer.0 - canvas[0]), f64::from(pointer.1 - canvas[1])];
    let world = |rt: &mut rune::Runtime<State>| {
        let mut found = ([0.0; 2], 0.0);
        rt.update(|s: &mut State, _| found = (s.canvases[BOARD].world_at(local), s.canvases[BOARD].points_per_nm));
        found
    };
    let (held, _) = world(&mut rt);
    for dy in [-40.0, -13.0, 27.0, 80.0] {
        rt.wheel_event(rune::WheelEvent::new(0.0, dy).at(pointer.0, pointer.1));
        rt.frame(1.0 / 60.0);
        let (now, points_per_nm) = world(&mut rt);
        assert!((now[0] - held[0]).abs() * points_per_nm < 0.01 && (now[1] - held[1]).abs() * points_per_nm < 0.01, "{dy}: {held:?} {now:?}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_two_finger_double_tap_recovers_the_board_after_zooming_off_centre() {
    let (mut rt, (x, y)) = board();
    let [_, _, w, h] = super::layout_tests::rect_of(&rt, &format!("canvas{BOARD}"));
    rt.update(|s: &mut State, _| {
        s.canvases[BOARD].set_viewport([f64::from(w), f64::from(h)]);
        s.fit(super::View::Board, false);
    });
    rt.frame(0.0);
    let before = scale(&mut rt);
    let centre = super::right_drag_tests::centre(&mut rt);
    rt.magnify_event(rune::MagnifyEvent::new(0.75).at(x + 84.0, y - 112.0));
    rt.frame(0.0);
    assert!((scale(&mut rt) / before - 1.75).abs() < 1e-6);
    assert_ne!(super::right_drag_tests::centre(&mut rt), centre);
    rt.smart_magnify(x, y);
    rt.frame(0.0);
    assert!((scale(&mut rt) / before - 1.0).abs() < 1e-6, "double tap should fit the board");
    assert_eq!(super::right_drag_tests::centre(&mut rt), centre);
}
