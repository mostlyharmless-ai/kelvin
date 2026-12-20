// Port of KiCad 10.0.8 qa/tests/spice/test_ngspice_helpers.cpp.

use super::circuit_model::{command_to_sim_type, parse_dc_command, parse_noise_command, parse_pz_command, vector_to_signal};
use super::{SimType, trace, type_to_name};

#[test]
fn command_to_sim_type_cases() {
    let cases = [
        (".op", SimType::Op),
        (".option TEMP=27", SimType::Unknown),
        (".tran 0 1 0.1", SimType::Tran),
        (".tran 0 1 0.1 UIC", SimType::Tran),
        (".ac dec 10 1 10K", SimType::Ac),
        (".ac dec 10 1K 100MEG", SimType::Ac),
        (".ac lin 100 1 100HZ", SimType::Ac),
        (".dc VIN 0.25 5.0 0.25", SimType::Dc),
        (".dc VDS 0 10 .5 VGS 0 5 1", SimType::Dc),
        (".dc VCE 0 10 .25 IB 0 10u 1u", SimType::Dc),
        (".dc RLoad 1k 2k 100", SimType::Dc),
        (".dc TEMP -15 75 5", SimType::Dc),
        (".disto dec 10 1kHz 100MEG", SimType::Disto),
        (".disto dec 10 1kHz 100MEG 0.9", SimType::Disto),
        (".noise v(5) VIN dec 10 1kHz 100MEG", SimType::Noise),
        (".noise v(5,3) V1 oct 8 1.0 1.0e6 1", SimType::Noise),
        (".pz 1 0 3 0 cur pol", SimType::Pz),
        (".pz 2 3 5 0 vol zer", SimType::Pz),
        (".pz 4 1 4 1 cur pz", SimType::Pz),
        (".SENS V(1,OUT)", SimType::Sens),
        (".SENS V(OUT) AC DEC 10 100 100k", SimType::Sens),
        (".SENS I(VTEST)", SimType::Sens),
        (".tf v(5, 3) VIN", SimType::Tf),
        (".tf i(VLOAD) VIN", SimType::Tf),
    ];
    for (command, expected) in cases {
        assert_eq!(command_to_sim_type(command), expected, "{command}");
        assert_eq!(command_to_sim_type(&format!("{command}\n")), expected, "{command} with a newline");
    }
}

#[test]
fn vector_to_signal_cases() {
    let current = |vector: &str, signal: &str| (vector.to_string(), signal.to_string(), trace::CURRENT);
    let voltage = |vector: &str| (vector.to_string(), format!("V({vector})"), trace::VOLTAGE);
    let unknown = |vector: &str| (vector.to_string(), String::new(), trace::UNKNOWN);
    let mut cases = Vec::new();
    for (vector, signal) in [
        ("@c3[i]", "I(C3)"),
        ("@r12[i]", "I(R12)"),
        ("@r7[i]", "I(R7)"),
        ("@l2[i]", "I(L2)"),
        ("@c2[i]", "I(C2)"),
        ("@r6[i]", "I(R6)"),
        ("@r5[i]", "I(R5)"),
        ("@r10[i]", "I(R10)"),
        ("@q3[ie]", "Ie(Q3)"),
        ("@q3[ic]", "Ic(Q3)"),
        ("@q3[ib]", "Ib(Q3)"),
        ("@r11[i]", "I(R11)"),
        ("@r8[i]", "I(R8)"),
        ("@q1[ie]", "Ie(Q1)"),
        ("@q1[ic]", "Ic(Q1)"),
        ("@q1[ib]", "Ib(Q1)"),
        ("@r1[i]", "I(R1)"),
        ("@l1[i]", "I(L1)"),
        ("@c4[i]", "I(C4)"),
        ("@r2[i]", "I(R2)"),
        ("@q2[ig]", "Ig(Q2)"),
        ("@q2[id]", "Id(Q2)"),
        ("@q2[is]", "Is(Q2)"),
        ("@v2[i]", "I(V2)"),
        ("@r9[i]", "I(R9)"),
        ("@c1[i]", "I(C1)"),
        ("@v1[i]", "I(V1)"),
        ("@r3[i]", "I(R3)"),
        ("@r4[i]", "I(R4)"),
    ] {
        cases.push(current(vector, signal));
    }
    for vector in
        ["vout", "net-_q3-pad2_", "net-_q2-pad3_", "net-_q2-pad1_", "net-_q1-pad3_", "net-_l2-pad1_", "net-_c4-pad2_", "net-_c3-pad1_", "net-_c1-pad2_", "/vin", "/vbase", "+12v"]
    {
        cases.push(voltage(vector));
    }
    for vector in ["@m1[cgs]", "@d1[g11]", "@d1[c12]", "@d1[y21]", "@n1[vth0]", "@mn1[gm]", "@m.xmos1.xmos2.m1[vdsat]"] {
        cases.push(unknown(vector));
    }
    for (vector, signal, trace_type) in cases {
        assert_eq!(vector_to_signal(&vector), (trace_type, signal), "{vector}");
    }
}

#[test]
fn type_to_name_cases() {
    let cases = [
        (SimType::Op, "OP", "DC Operating Point"),
        (SimType::Ac, "AC", "Small-Signal Analysis"),
        (SimType::Dc, "DC", "DC Sweep Analysis"),
        (SimType::Tran, "TRAN", "Transient Analysis"),
        (SimType::Noise, "NOISE", "Noise Analysis"),
        (SimType::Pz, "PZ", "Pole-Zero Analysis"),
        (SimType::Tf, "TF", "Transfer Function Analysis"),
        (SimType::Sp, "SP", "S-Parameter Analysis"),
        (SimType::Fft, "FFT", "Frequency Content Analysis"),
        (SimType::Unknown, "Custom", "Custom"),
    ];
    for (sim_type, short, long) in cases {
        assert_eq!(type_to_name(sim_type, true), short);
        assert_eq!(type_to_name(sim_type, false), long);
    }
}

#[test]
fn parse_commands() {
    let (source1, source2) = parse_dc_command(".dc VDS 0 10 .5 VGS 0 5 1").unwrap();
    assert_eq!((source1.source.as_str(), source1.vend.to_double(), source1.vincrement.to_double()), ("VDS", 10.0, 0.5));
    assert_eq!((source2.source.as_str(), source2.vstart.to_double(), source2.vend.to_double()), ("VGS", 0.0, 5.0));
    let (_, none) = parse_dc_command(".dc VIN 0.25 5.0 0.25").unwrap();
    assert!(none.source.is_empty());
    assert!(parse_dc_command(".tran 1u 1m").is_none());

    let pz = parse_pz_command(".pz 1 0 3 0 cur pol").unwrap();
    assert_eq!((pz.input.as_str(), pz.output.as_str(), pz.transfer_function.as_str()), ("1", "3", "cur"));
    assert!(pz.poles && !pz.zeros);

    let noise = parse_noise_command(".noise v(5,3) V1 oct 8 1.0 1.0e6 1").unwrap();
    assert_eq!((noise.output.as_str(), noise.reference.as_str(), noise.source.as_str(), noise.scale.as_str()), ("5", "3", "V1", "oct"));
    assert_eq!((noise.pts.to_double(), noise.f_start.to_double(), noise.f_stop.to_double(), noise.save_all), (8.0, 1.0, 1.0e6, true));
    assert!(parse_noise_command(".noise i(5) V1 dec 10 1 1k").is_none());
}

#[test]
fn query_default_options_are_the_simulator_flags() {
    assert_eq!(super::queries::DEFAULT_OPTIONS.parse::<u32>(), Ok(crate::sch::netlist::spice::OPTION_DEFAULT_FLAGS));
}

#[test]
fn measurement_units_and_texts() {
    use super::measure::{measurement_text, parse_measurement};
    let cases = [
        (SimType::Tran, "AVG V(/out) from=100m to=120m", "AVG V(/out) from=100m to=120m", Some("V")),
        (SimType::Tran, "AVG P(R1)", "AVG R1:power", Some("W")),
        (SimType::Tran, "INTEG P(R1)", "INTEG R1:power", Some("J")),
        (SimType::Tran, "INTEG I(R1)", "INTEG I(R1)", Some("A.s")),
        (SimType::Tran, "max_at v(out)", "max_at v(out)", Some("s")),
        (SimType::Ac, "MAX_AT VDB(out)", "MAX_AT VDB(out)", Some("Hz")),
        (SimType::Ac, "MAX VDB(out)", "MAX VDB(out)", Some("dB")),
        (SimType::Noise, "INTEG V(x)", "INTEG V(x)", Some("V·Hz")),
        (SimType::Dc, "INTEG V(x)", "INTEG V(x)", Some("V·?")),
        (SimType::Tran, "MAX out", "MAX out", None),
    ];
    for (sim_type, text, command, units) in cases {
        assert_eq!(parse_measurement(sim_type, text), (command.to_string(), units.map(str::to_string)), "{text}");
    }
    let format = crate::sim::spice_value::SpiceValueFormat::from_string("3~V");
    assert_eq!(measurement_text(Some(0.5), &format), "500mV");
    assert_eq!(measurement_text(None, &format), "?");
}

#[test]
fn user_signal_net_names_are_quoted() {
    use super::measure::quote_net_names;
    let nets = ["/out".to_string(), "out".to_string()];
    assert_eq!(quote_net_names("V(/out)*2", &nets[..1]), "V(\"/out\")*2");
    assert_eq!(quote_net_names("V(out_2)-V(out)", &nets[1..]), "V(\"out_2\")-V(\"out\")");
    assert_eq!(quote_net_names("V(in)", &nets), "V(in)");
}

#[test]
fn legacy_workbook_loads_and_saves_as_json() {
    use super::workbook::Workbook;
    let legacy = "version 5\n1\n9\n.tran 1u 10m\n2\n257\nV(/out)\nrgb(55, 126, 184)|cursor1=0.001:3~s:3~V|dottedSecondary\n0\n$LEGEND\n10 20\n1\nAVG V(/out)\n2~V\n1\nV(/out)*2\n.tran 1u 10m\n";
    let mut workbook = Workbook::default();
    workbook.load(legacy).unwrap();
    let tab = &workbook.tabs[0];
    assert_eq!(tab.sim_command, ".tran 1u 10m\n");
    let plot = tab.plot.as_ref().unwrap();
    assert_eq!(plot.traces.keys().collect::<Vec<_>>(), ["V(/out)1"]);
    assert_eq!(plot.traces["V(/out)1"].cursors.get(&1), Some(&0.001));
    assert!(plot.dotted_secondary && plot.legend_shown && plot.grid_shown);
    assert_eq!(plot.legend_position, (10, 20));
    let saved = workbook.save();
    let expected = r#"{
  "custom_cursors": 2,
  "last_sch_text_sim_command": ".tran 1u 10m",
  "tabs": [
    {
      "analysis": "TRAN",
      "commands": [
        ".tran 1u 10m\n"
      ],
      "dottedSecondary": true,
      "legend": {
        "x": 10,
        "y": 20
      },
      "margins": {
        "bottom": 45,
        "left": 70,
        "right": 70,
        "top": 30
      },
      "measurements": [
        {
          "expr": "AVG V(/out)",
          "format": "2~V"
        }
      ],
      "showGrid": true,
      "traces": [
        {
          "color": "rgb(55, 126, 184)",
          "cursor1": {
            "position": 0.001,
            "x_format": "3~s",
            "y_format": "3~V"
          },
          "cursorD": {
            "x_format": "3~s",
            "y_format": "3~V"
          },
          "signal": "V(/out)",
          "trace_type": 257
        }
      ]
    }
  ],
  "user_defined_signals": [
    "V(/out)*2"
  ],
  "version": 7
}
"#;
    assert_eq!(saved, expected);
}

#[test]
#[ignore = "release: Spawns ngspice for five multi-run steps on copied corpus project"]
fn a_multi_run_runs_each_step_and_combines_the_runs() {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::frame::{simulate, trace_data, vector_name_from_signal_name};
    use super::measure::RunExtras;
    use super::multi_run::{MultiRunTuner, calculate_multi_run_steps, new_multi_run_tuner, simulate_multi_run};
    use super::ngspice::Ngspice;
    use super::plot_tab::set_trace_data;
    use crate::sch::netlist::spice::OPTION_DEFAULT_FLAGS;
    use crate::sch::netlist::with_netlist;

    let tuner = |reference: &str, min: f64, max: f64, step_count: i32| MultiRunTuner { reference: reference.to_string(), min, max, step_count };
    let steps = calculate_multi_run_steps(&[tuner("A", 1.0, 3.0, 3), tuner("B", 10.0, 50.0, 5)]);
    assert_eq!(steps.len(), 12);
    assert_eq!(steps[1], [("A".to_string(), 1.0), ("B".to_string(), 20.0)]);
    assert_eq!(steps[11], [("A".to_string(), 3.0), ("B".to_string(), 20.0)]);
    assert_eq!(calculate_multi_run_steps(&[tuner("A", 1.0, 2.0, 1)]), [[("A".to_string(), 1.0)], [("A".to_string(), 2.0)]]);

    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/eeschema/spice_netlists/legacy_sallen_key");
    let dir = crate::test_ref::scratch("multi-run");
    for entry in std::fs::read_dir(&source).unwrap().flatten() {
        std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    let ngspice = Ngspice::locate().unwrap();
    let timeout = Some(Duration::from_secs(120));
    with_netlist(&dir.join("legacy_sallen_key.kicad_sch"), |netlist| {
        assert_eq!(new_multi_run_tuner(netlist, "R9").unwrap_err().0, "R9 not found");
        assert!(new_multi_run_tuner(netlist, "U1").unwrap_err().0.starts_with("U1 has simulation model of type"));
        let r1 = new_multi_run_tuner(netlist, "R1").unwrap();
        assert_eq!(r1, tuner("R1", 500.0, 2000.0, 5));

        let multi = simulate_multi_run(netlist, &ngspice, "", OPTION_DEFAULT_FLAGS, &RunExtras::default(), &[r1], timeout).unwrap();
        assert_eq!(multi.runs.len(), 5);
        let last = multi.last();
        let (vector, trace_type) = vector_name_from_signal_name("V(/lowpass) (gain)", last.sim_type, &last.command, &BTreeMap::new());
        let combined = multi.trace(&vector, trace_type).unwrap();
        assert_eq!(combined.multi_run_labels, ["R1=500", "R1=875", "R1=1.25k", "R1=1.625k", "R1=2k"]);
        assert_eq!((combined.sweep_count, combined.sweep_size), (5, 61));

        let extras = RunExtras { tuners: vec![("R1".to_string(), 1250.0)], ..RunExtras::default() };
        let tuned = simulate(netlist, &ngspice, "", OPTION_DEFAULT_FLAGS, &extras, timeout).unwrap();
        let single = set_trace_data(tuned.sim_type, trace_data(&tuned, &vector, trace_type).unwrap());
        assert!(!single.is_multi_run());
        assert_eq!(combined.x[2 * 61..3 * 61], single.x[..]);
        assert_eq!(combined.y[2 * 61..3 * 61], single.y[..]);
        assert_ne!(combined.y[..61], combined.y[4 * 61..]);

        let (x, y) = (&combined.x, &combined.y);
        let at = (x[10] + x[11]) / 2.0;
        assert_eq!(combined.cursor_y(at), y[10] + (y[11] - y[10]) / (x[11] - x[10]) * (at - x[10]));
        Ok(())
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_workbook_text_of_tabs_loads_back_as_the_same_tabs_and_traces() {
    use super::workbook::Workbook;
    use crate::core::Engine;
    let tabs = serde_json::json!([
        { "command": ".tran 1u 10m", "signals": ["V(/out)", "I(R1)"], "cursors": [0.001, null] },
        { "command": ".ac dec 10 1 1meg", "signals": ["V(/out) (gain)", "V(/out) (phase)"] },
    ]);
    let reply = Engine::empty().query("sim.workbook_text", &serde_json::json!({ "tabs": tabs })).unwrap();
    let mut workbook = Workbook::default();
    workbook.load(reply["workbook"].as_str().unwrap()).unwrap();
    let commands: Vec<&str> = workbook.tabs.iter().map(|tab| tab.sim_command.as_str()).collect();
    assert_eq!(commands, [".tran 1u 10m", ".ac dec 10 1 1meg"]);
    let names = |index: usize| workbook.tabs[index].plot.as_ref().unwrap().traces.values().map(|trace| trace.display_name()).collect::<Vec<_>>();
    assert_eq!(names(0), ["I(R1)", "V(/out)"]);
    assert_eq!(names(1), ["V(/out) (phase)", "V(/out) (gain)"]);
    assert!(workbook.tabs[0].plot.as_ref().unwrap().traces.values().all(|trace| trace.cursors.get(&1) == Some(&0.001) && trace.cursors.get(&2).is_none()));
    assert!(workbook.tabs[1].plot.as_ref().unwrap().traces.values().all(|trace| trace.cursors.is_empty()));
}

#[test]
fn the_trace_colors_of_the_tabs_are_saved_and_load_back() {
    use super::workbook::Workbook;
    use crate::core::Engine;
    let tabs = serde_json::json!([{ "command": ".tran 1u 10m", "signals": ["V(/out)", "I(R1)"], "colors": ["#112233", null] }]);
    let reply = Engine::empty().query("sim.workbook_text", &serde_json::json!({ "tabs": tabs })).unwrap();
    let mut workbook = Workbook::default();
    workbook.load(reply["workbook"].as_str().unwrap()).unwrap();
    let traces = &workbook.tabs[0].plot.as_ref().unwrap().traces;
    let colour_of = |name: &str| traces.values().find(|trace| trace.display_name() == name).unwrap().color;
    assert_eq!(crate::settings::color4d::Color4d::from_colour(colour_of("V(/out)")).to_css_string(), "rgb(17, 34, 51)");
    assert_ne!(colour_of("I(R1)"), colour_of("V(/out)"), "a null keeps the color that KiCad gives");
}

#[test]
fn a_workbook_with_four_cursors_and_formats_loads_back_with_the_same_cursors_and_formats() {
    use super::workbook::Workbook;
    use crate::core::Engine;
    let tabs = serde_json::json!([{ "command": ".tran 1u 10m", "signals": ["V(/out)"], "cursors": [0.001, 0.002, 0.003, null] }]);
    let formats = serde_json::json!([
        { "x": "3~s", "y": "3~V" },
        { "x": "3~s", "y": "3~V" },
        { "x": "3~s", "y": "3~V" },
        { "x": "5ms", "y": "2mV" },
        { "x": "3~s", "y": "3~V" },
    ]);
    let reply = Engine::empty().query("sim.workbook_text", &serde_json::json!({ "tabs": tabs, "cursor_formats": formats })).unwrap();
    let mut workbook = Workbook::default();
    workbook.load(reply["workbook"].as_str().unwrap()).unwrap();
    assert_eq!(workbook.custom_cursors_cnt, 5, "KiCad creates cursors 3 and 4 and no more: its loop bound follows the count that it raises");
    let trace = workbook.tabs[0].plot.as_ref().unwrap().traces.values().next().unwrap();
    assert_eq!(trace.cursors.iter().map(|(id, x)| (*id, *x)).collect::<Vec<_>>(), [(1, 0.001), (2, 0.002), (3, 0.003)]);
    assert_eq!(workbook.cursor_formats[3][0].to_format_string(), "5ms");
}

fn ngspice_run(netlist: &str) -> Option<super::ngspice::SimResults> {
    use std::time::Duration;

    use super::ngspice::{Ngspice, Session};

    let ngspice = Ngspice::locate().ok()?;
    let session = Session { before: Vec::new(), netlist: netlist.to_string(), after_load: Vec::new(), after_run: Vec::new(), input_dir: None, timeout: Some(Duration::from_secs(60)), live: Default::default() };
    Some(ngspice.run(&session).unwrap())
}

#[test]
fn an_sp_run_gives_the_scattering_parameters_of_a_series_resistor() {
    let Some(results) = ngspice_run(".title series
V1 in 0 dc 0 ac 1 portnum 1 z0 50
R1 in out 50
V2 out 0 dc 0 ac 0 portnum 2 z0 50
.sp dec 3 1k 1Meg
.end
") else { return };
    assert_eq!(super::circuit_model::command_to_sim_type(".sp dec 3 1k 1Meg"), super::SimType::Sp);
    let vectors = results.all_vectors();
    let s11 = results.get_complex_vector("s_1_1", None);
    let s21 = results.get_complex_vector("s_2_1", None);
    assert_eq!(s11.len(), 10, "{vectors:?}");
    for ((re11, im11), (re21, im21)) in s11.iter().zip(&s21) {
        assert!((re11 - 1.0 / 3.0).abs() < 1e-6 && im11.abs() < 1e-6, "S11 of a 50 ohm series resistor between 50 ohm ports is 1/3: {re11} {im11}");
        assert!((re21 - 2.0 / 3.0).abs() < 1e-6 && im21.abs() < 1e-6, "S21 is 2/3: {re21} {im21}");
    }
}

#[test]
#[ignore = "release: Spawns ngspice twice"]
fn a_pz_run_gives_the_pole_of_an_rc_low_pass_and_a_disto_run_gives_no_distortion_for_a_linear_circuit() {
    let circuit = "V1 in 0 dc 0 ac 1
R1 in out 1k
C1 out 0 159.15494309n
";
    let Some(poles) = ngspice_run(&format!(".title rc
{circuit}.pz in 0 out 0 vol pol
.end
")) else { return };
    assert_eq!(super::circuit_model::command_to_sim_type(".pz in 0 out 0 vol pol"), super::SimType::Pz);
    let pole = poles.get_complex_vector("pole(1)", None);
    assert_eq!(pole.len(), 1, "{:?}", poles.all_vectors());
    assert!((pole[0].0 + 6283.185).abs() < 1.0 && pole[0].1.abs() < 1e-3, "the pole of 1 kohm and 159.155 nF is at -2*pi*1000 rad/s: {:?}", pole[0]);
    let distortion = ngspice_run(&format!(".title rc
{circuit}.disto dec 3 100 10k
.end
")).unwrap();
    assert_eq!(super::circuit_model::command_to_sim_type(".disto dec 3 100 10k"), super::SimType::Disto);
    assert_eq!(distortion.get_real_vector("frequency", None).len(), 7);
    assert!(distortion.all_vectors().iter().all(|name| !name.starts_with("d2") && !name.starts_with("d3")) || distortion.get_real_vector("d2", None).iter().all(|value| value.abs() < 1e-12));
}

#[test]
fn sim_run_with_a_multi_run_tuner_gives_one_sweep_for_each_step_with_its_label() {
    use std::path::PathBuf;

    use serde_json::json;

    use super::ngspice::Ngspice;
    use crate::core::Engine;

    if Ngspice::locate().is_err() {
        return;
    }
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/eeschema/spice_netlists/legacy_sallen_key");
    let dir = crate::test_ref::scratch("sim-run-multi");
    for entry in std::fs::read_dir(&source).unwrap().flatten() {
        std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    let engine = Engine::open(&dir.join("legacy_sallen_key.kicad_sch")).unwrap();
    let args = |multi_run: serde_json::Value| json!({ "command": ".ac dec 5 1k 100k", "signals": ["V(/lowpass) (gain)"], "multi_run": multi_run });
    let single = engine.query("sim.run", &args(json!([]))).unwrap();
    assert_eq!(single["traces"][0]["sweeps"], 1);
    assert_eq!(single["traces"][0]["run_labels"], json!([]));
    let points = single["traces"][0]["y"].as_array().unwrap().len();
    let multi = engine.query("sim.run", &args(json!(["R1=1k:4k:3"]))).unwrap();
    let trace = &multi["traces"][0];
    assert_eq!((trace["sweeps"].as_u64(), trace["sweep_size"].as_u64()), (Some(3), Some(points as u64)), "{multi}");
    assert_eq!(trace["y"].as_array().unwrap().len(), 3 * points);
    assert_eq!(trace["run_labels"], json!(["R1=1k", "R1=2.5k", "R1=4k"]));
    let refused = engine.query("sim.run", &args(json!(["R1=1k:4k"])));
    assert!(refused.is_err());
}

#[test]
fn the_csv_export_writes_nan_for_a_trace_with_fewer_rows_than_the_first() {
    use super::plot_tab::{PlotTrace, export_csv};
    let trace = |name: &str, x: Vec<f64>, y: Vec<f64>| PlotTrace { name: name.to_string(), trace_type: 0, x, y, sweep_count: 1, sweep_size: 0, multi_run_labels: Vec::new() };
    let mut traces = std::collections::BTreeMap::new();
    traces.insert("a".to_string(), trace("a", vec![0.0, 1.0], vec![1.0, 2.0]));
    traces.insert("b".to_string(), trace("b", vec![0.0, 1.0], vec![5.0]));
    let text = export_csv("time", &traces).unwrap();
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!(lines[1], "0;1;5;");
    assert_eq!(lines[2], "1;2;nan;", "{text}");
}

#[test]
fn the_vectors_of_a_run_come_in_the_order_of_the_ngspice_library_as_kicad_lists_them() {
    let Some(results) = ngspice_run(".title divider
V1 in 0 dc 1
R1 in out 1k
R2 out mid 1k
R3 mid 0 1k
.op
.end
") else { return };
    assert_eq!(results.all_vectors(), ["v1#branch", "mid", "out", "in"]);
}

#[test]
fn a_probe_on_a_sheet_below_the_root_names_the_net_of_that_sheet() {
    let source = crate::test_ref::reference("kicad/demos/simulation/subsheets");
    let dir = crate::test_ref::scratch("probe-subsheet");
    for entry in std::fs::read_dir(source).unwrap().filter_map(Result::ok).filter(|e| e.path().is_file()) {
        std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    let engine = crate::core::Engine::open(&dir.join("mainsheet.kicad_pro")).unwrap();
    let at = |document: Option<&str>| {
        let mut args = serde_json::json!({ "x": 1_593_850, "y": 876_300, "threshold": 100 });
        if let Some(name) = document {
            args["document"] = serde_json::json!(name);
        }
        engine.query("sim.probe", &args)
    };
    let below = at(Some("subsheet1.kicad_sch")).unwrap();
    assert!(below["signal"].as_str().is_some_and(|signal| signal.starts_with("V(")), "{below}");
    assert!(at(Some("nothing.kicad_sch")).is_err(), "a sheet file that the design lacks is refused");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "release: Live ngspice run with stop after three snapshots"]
fn a_run_shows_the_vectors_that_exist_while_it_goes_and_a_stop_ends_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::ngspice::{CANCELLED, Live, Ngspice, Session, SimResults};

    let Ok(ngspice) = Ngspice::locate() else { return };
    let stop = Arc::new(AtomicBool::new(false));
    let lengths = Arc::new(Mutex::new(Vec::<usize>::new()));
    let live = Live(Some(Arc::new({
        let (stop, lengths) = (stop.clone(), lengths.clone());
        move |results: SimResults| {
            let mut seen = lengths.lock().unwrap();
            seen.push(results.get_real_vector("time", None).len());
            if seen.iter().filter(|length| **length > 0).count() >= 3 {
                stop.store(true, Ordering::Relaxed);
            }
        }
    })));
    let netlist = ".title live\nV1 in 0 pulse(0 1 0 1n 1n 1u 2u)\nR1 in out 1k\nC1 out 0 1n\n.tran 1n 5m\n.end\n";
    let session = Session { netlist: netlist.to_string(), timeout: Some(Duration::from_secs(120)), live, ..Session::default() };
    let outcome = ngspice.run_with(&session, Some(&stop));
    assert_eq!(outcome.err().map(|error| error.0), Some(CANCELLED.to_string()), "the stop ends the run");
    let seen = lengths.lock().unwrap().clone();
    let filled: Vec<usize> = seen.iter().copied().filter(|length| *length > 0).collect();
    assert!(filled.len() >= 3, "the plot shows points before the run ends: {seen:?}");
    assert!(filled.windows(2).all(|pair| pair[0] <= pair[1]) && filled.last() > filled.first(), "the plot grows while the run goes: {filled:?}");
}
