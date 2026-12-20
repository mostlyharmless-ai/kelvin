use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::import::common::eeschema_jobs_handler;
use crate::jobs::{Job, SymUpgrade};
use crate::sch::common::LibId;
use crate::sch::field::FieldId;
use crate::sch::lib_symbol::LibSymbol;

use super::connection::{HttpLibConnection, set_part_extended_data};
use super::sch_io_http_lib::SchIoHttpLib;
use super::settings::{HttpLibCategory, HttpLibPart, HttpLibSource, HttpLibSourceType};
use super::transport::{Retriever, get};

const ROOT_URL: &str = "http://fake.test/v1/";

#[derive(Default)]
struct FakeServer {
    responses: Mutex<BTreeMap<String, (u16, String)>>,
    requests: Mutex<Vec<String>>,
}

impl FakeServer {
    fn standard(root_url: &str) -> Arc<FakeServer> {
        let server = Arc::new(FakeServer::default());
        server.install_standard_library(root_url);
        server
    }

    fn set_response(&self, url: &str, status: u16, body: &str) {
        self.responses.lock().expect("a test does not panic").insert(url.to_string(), (status, body.to_string()));
    }

    fn request_count(&self, url: &str) -> usize {
        self.requests.lock().expect("a test does not panic").iter().filter(|request| *request == url).count()
    }

    fn retriever(self: &Arc<FakeServer>) -> Retriever {
        let server = Arc::clone(self);
        Box::new(move |url| {
            server.requests.lock().expect("a test does not panic").push(url.to_string());
            Ok(server.responses.lock().expect("a test does not panic").get(url).cloned().unwrap_or((404, String::new())))
        })
    }

    fn install_standard_library(&self, root: &str) {
        self.set_response(root, 200, r#"{"categories": "categories.json", "parts": "parts"}"#);
        self.set_response(
            &format!("{root}categories.json"),
            200,
            r#"[
  { "id": "1", "name": "Resistors",  "description": "Resistors" },
  { "id": "2", "name": "Capacitors", "description": "Capacitors" }
]"#,
        );
        self.set_response(
            &format!("{root}parts/category/1.json"),
            200,
            r#"[
  { "id": "res-10k",  "name": "R_10K",  "description": "10 kOhms resistor" },
  { "id": "res-100k", "name": "R_100K", "description": "100 kOhms resistor" }
]"#,
        );
        self.set_response(&format!("{root}parts/category/2.json"), 200, r#"[ { "id": "cap-100n", "name": "C_100n", "description": "100 nF capacitor" } ]"#);
        self.set_response(
            &format!("{root}parts/res-10k.json"),
            200,
            r#"{
  "id": "res-10k",
  "name": "R_10K",
  "exclude_from_bom": "False",
  "exclude_from_board": "False",
  "exclude_from_sim": "False",
  "description": "10 kOhms resistor",
  "keywords": "resistor",
  "footprint_filters": ["Resistor_SMD:R_0603_1608Metric"],
  "fields": {
    "footprint": { "value": "Resistor_SMD:R_0603_1608Metric", "visible": "False" },
    "value":     { "value": "10k" },
    "reference": { "value": "R" }
  }
}"#,
        );
        self.set_response(
            &format!("{root}parts/res-100k.json"),
            200,
            r#"{
  "id": "res-100k",
  "name": "R_100K",
  "exclude_from_bom": "False",
  "exclude_from_board": "False",
  "exclude_from_sim": "False",
  "description": "100 kOhms resistor",
  "fields": {
    "footprint": { "value": "Resistor_SMD:R_0603_1608Metric", "visible": "False" },
    "value":     { "value": "100k" },
    "reference": { "value": "R" }
  }
}"#,
        );
        self.set_response(
            &format!("{root}parts/cap-100n.json"),
            200,
            r#"{
  "id": "cap-100n",
  "name": "C_100n",
  "description": "100 nF capacitor",
  "fields": {
    "footprint": { "value": "Capacitor_SMD:C_0603_1608Metric", "visible": "False" },
    "value":     { "value": "100n" },
    "reference": { "value": "C" }
  }
}"#,
        );
    }
}

fn test_source() -> HttpLibSource {
    HttpLibSource { source_type: HttpLibSourceType::RestApi, root_url: ROOT_URL.to_string(), ..HttpLibSource::default() }
}

fn connect_to_standard_library(server: &Arc<FakeServer>) -> HttpLibConnection {
    HttpLibConnection::with_retriever(&test_source(), true, server.retriever())
}

fn no_source(_: &LibId) -> Option<LibSymbol> {
    None
}

#[test]
fn a_valid_endpoint_syncs_categories() {
    let conn = connect_to_standard_library(&FakeServer::standard(ROOT_URL));
    assert!(conn.is_valid_endpoint());
    let categories = conn.categories();
    assert_eq!(categories.len(), 2);
    assert_eq!(categories[0].name, "Resistors");
    assert_eq!(conn.category_description("Resistors"), "Resistors");
    assert_eq!(conn.category_description("Capacitors"), "Capacitors");
}

#[test]
fn invalid_endpoint_cases() {
    let cases: &[(&str, fn())] = &[
        ("an_empty_response_is_invalid", || {
    let server = Arc::new(FakeServer::default());
    server.set_response(ROOT_URL, 200, "");
    let conn = HttpLibConnection::with_retriever(&test_source(), true, server.retriever());
    assert!(!conn.is_valid_endpoint());
    assert!(conn.last_error().contains("empty response"));
}),
        ("a_status_other_than_200_is_invalid", || {
    let server = Arc::new(FakeServer::default());
    server.set_response(ROOT_URL, 500, "");
    let conn = HttpLibConnection::with_retriever(&test_source(), true, server.retriever());
    assert!(!conn.is_valid_endpoint());
    assert!(conn.last_error().contains("error code"));
}),
        ("malformed_json_is_invalid", || {
    let server = Arc::new(FakeServer::default());
    server.set_response(ROOT_URL, 200, "not json");
    let conn = HttpLibConnection::with_retriever(&test_source(), true, server.retriever());
    assert!(!conn.is_valid_endpoint());
    assert!(!conn.last_error().is_empty());
}),
        ("a_transport_failure_is_invalid", || {
    let conn = HttpLibConnection::with_retriever(&test_source(), true, Box::new(|_| Err("connection refused".to_string())));
    assert!(!conn.is_valid_endpoint());
    assert_eq!(conn.last_error(), "connection refused");
}),
    ];
    for &(label, case) in cases {
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(case)) {
            let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("panic");
            panic!("{label}: {message}");
        }
    }
}

#[test]
fn select_all_fills_the_parts_and_the_relation_cache() {
    let mut conn = connect_to_standard_library(&FakeServer::standard(ROOT_URL));
    let category = HttpLibCategory { id: "1".to_string(), ..HttpLibCategory::default() };
    let parts = conn.select_all(&category).expect("category 1 lists");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].name, "R_10K");
    assert!(!parts[0].details_loaded);
    assert_eq!(conn.cached_part_relation("R_10K"), Some(("res-10k".to_string(), "1".to_string())));
    assert!(conn.has_cached_parts());
    conn.clear_part_cache();
    assert!(!conn.has_cached_parts());
}

#[test]
fn select_one_fetches_once_and_then_serves_the_cache() {
    let server = FakeServer::standard(ROOT_URL);
    let mut conn = connect_to_standard_library(&server);
    let part = conn.select_one("res-10k").expect("res-10k is served");
    assert_eq!(part.name, "R_10K");
    assert!(part.details_loaded);
    let footprint = part.fields.iter().find(|(name, _)| name == "footprint").expect("the part has a footprint field");
    assert_eq!(footprint.1.0, "Resistor_SMD:R_0603_1608Metric");
    assert_eq!(part.fields.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["footprint", "value", "reference"]);

    assert!(conn.select_one("res-10k").is_some());
    assert_eq!(server.request_count(&format!("{ROOT_URL}parts/res-10k.json")), 1);
}

#[test]
fn select_one_fetches_again_when_the_cache_lifetime_is_zero() {
    let server = FakeServer::standard(ROOT_URL);
    let source = HttpLibSource { timeout_parts: 0, ..test_source() };
    let mut conn = HttpLibConnection::with_retriever(&source, true, server.retriever());
    assert!(conn.select_one("res-10k").is_some());
    assert!(conn.select_one("res-10k").is_some());
    assert_eq!(server.request_count(&format!("{ROOT_URL}parts/res-10k.json")), 2);
}

#[test]
fn select_one_reports_a_404() {
    let server = FakeServer::standard(ROOT_URL);
    server.set_response(&format!("{ROOT_URL}parts/missing.json"), 404, "");
    let mut conn = connect_to_standard_library(&server);
    assert!(conn.select_one("missing").is_none());
    assert!(conn.last_error().contains("404"));
}

#[test]
fn a_fetched_part_is_fetched_again_after_its_lifetime() {
    let server = FakeServer::standard(ROOT_URL);
    let source = HttpLibSource { timeout_parts: 1, ..test_source() };
    let mut conn = HttpLibConnection::with_retriever(&source, true, server.retriever());
    let url = format!("{ROOT_URL}parts/res-10k.json");
    assert!(conn.select_one("res-10k").is_some());
    assert_eq!(server.request_count(&url), 1);
    assert!(conn.select_one("res-10k").is_some());
    assert_eq!(server.request_count(&url), 1);
    std::thread::sleep(Duration::from_millis(1100));
    assert!(conn.select_one("res-10k").is_some());
    assert_eq!(server.request_count(&url), 2);
}

fn settings_path() -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/eeschema/test_http_lib.kicad_httplib")
}

fn plugin_on_fake_server(server: &Arc<FakeServer>, fast: bool) -> SchIoHttpLib {
    let mut plugin = SchIoHttpLib::new();
    let retriever_server = Arc::clone(server);
    plugin.set_connection_builder(Box::new(move |source| HttpLibConnection::with_retriever(source, true, retriever_server.retriever())));
    if fast {
        plugin.set_source_patcher(Box::new(|source| {
            source.timeout_parts = 1;
            source.timeout_categories = 1;
        }));
    }
    plugin
}

fn find(symbols: &[Arc<LibSymbol>], name: &str) -> Arc<LibSymbol> {
    symbols.iter().find(|symbol| symbol.name == name).cloned().unwrap_or_else(|| panic!("the library has {name}"))
}

fn text(symbol: &LibSymbol, id: FieldId) -> String {
    symbol.field(id).map(|field| field.text.text.clone()).unwrap_or_default()
}

#[test]
fn enumerate_lists_every_part() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, false);
    let symbols = plugin.enumerate_symbol_lib(&settings_path().to_string_lossy(), false, &no_source).expect("the library loads");
    let names: Vec<&str> = symbols.iter().map(|symbol| symbol.name.as_str()).collect();
    assert_eq!(names, ["C_100n", "R_100K", "R_10K"]);
    assert!(server.request_count(&format!("{ROOT_URL}categories.json")) >= 1);
    assert!(server.request_count(&format!("{ROOT_URL}parts/category/1.json")) >= 1);
}

#[test]
fn enumerate_materializes_the_fields() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, false);
    let symbols = plugin.enumerate_symbol_lib(&settings_path().to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(symbols.len(), 3);
    let r10k = find(&symbols, "R_10K");
    assert_eq!(text(&r10k, FieldId::Footprint), "Resistor_SMD:R_0603_1608Metric");
    assert_eq!(text(&r10k, FieldId::Value), "10k");
    assert_eq!(text(&r10k, FieldId::Description), "10 kOhms resistor");
    assert_eq!(r10k.keywords, "resistor");
    assert_eq!(r10k.sub_library_name, "Resistors");
    assert_eq!(r10k.lib_id.lib_nickname, "test_http_lib");
}

#[test]
fn sub_libraries_are_the_categories() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, false);
    plugin.check_library(&settings_path().to_string_lossy()).expect("the library connects");
    assert_eq!(plugin.get_sub_library_names(), ["Resistors", "Capacitors"]);
    assert_eq!(plugin.get_sub_library_description("Resistors"), "Resistors");
}

#[test]
fn load_symbol_returns_the_part() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, false);
    let path = settings_path().to_string_lossy().into_owned();
    plugin.check_library(&path).expect("the library connects");
    let symbol = plugin.load_symbol(&path, "R_10K", &no_source).expect("the library loads").expect("R_10K loads");
    assert_eq!(text(&symbol, FieldId::Footprint), "Resistor_SMD:R_0603_1608Metric");
    assert_eq!(text(&symbol, FieldId::Value), "10k");
}

#[test]
fn check_library_does_not_list_parts() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, false);
    plugin.check_library(&settings_path().to_string_lossy()).expect("the library connects");
    assert_eq!(server.request_count(&format!("{ROOT_URL}categories.json")), 1);
    assert_eq!(server.request_count(&format!("{ROOT_URL}parts/category/1.json")), 0);
    assert_eq!(server.request_count(&format!("{ROOT_URL}parts/res-10k.json")), 0);
}

#[test]
fn identical_metadata_does_not_materialize_again() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, true);
    let path = settings_path().to_string_lossy().into_owned();
    let first = plugin.enumerate_symbol_lib(&path, false, &no_source).expect("the library loads");
    let hash_before = plugin.get_modify_hash();
    std::thread::sleep(Duration::from_millis(1100));
    let again = plugin.enumerate_symbol_lib(&path, false, &no_source).expect("the library loads");
    assert_eq!(plugin.get_modify_hash(), hash_before);
    for symbol in &again {
        assert!(first.iter().any(|candidate| Arc::ptr_eq(candidate, symbol)));
    }
}

#[test]
fn a_metadata_change_materializes_again() {
    let server = FakeServer::standard(ROOT_URL);
    let mut plugin = plugin_on_fake_server(&server, true);
    let path = settings_path().to_string_lossy().into_owned();
    plugin.enumerate_symbol_lib(&path, false, &no_source).expect("the library loads");
    let hash_before = plugin.get_modify_hash();

    server.set_response(
        &format!("{ROOT_URL}parts/category/1.json"),
        200,
        r#"[
  { "id": "res-20k",  "name": "R_20K",  "description": "20 kOhms resistor" },
  { "id": "res-100k", "name": "R_100K", "description": "100 kOhms resistor" }
]"#,
    );
    server.set_response(
        &format!("{ROOT_URL}parts/res-20k.json"),
        200,
        r#"{
  "id": "res-20k",
  "name": "R_20K",
  "description": "20 kOhms resistor",
  "fields": {
    "footprint": { "value": "Resistor_SMD:R_0603_1608Metric", "visible": "False" },
    "value":     { "value": "20k" },
    "reference": { "value": "R" }
  }
}"#,
    );
    std::thread::sleep(Duration::from_millis(1100));

    let new_symbol = plugin.load_symbol(&path, "R_20K", &no_source).expect("the library loads").expect("R_20K loads");
    assert_eq!(text(&new_symbol, FieldId::Value), "20k");
    assert!(plugin.load_symbol(&path, "R_10K", &no_source).expect("the library loads").is_none());
    assert_ne!(plugin.get_modify_hash(), hash_before);
}

#[test]
fn description_precedence_cases() {
    let cases: &[(&str, fn())] = &[
        ("the_listing_description_survives_a_detail_without_one", || {
    let server = FakeServer::standard(ROOT_URL);
    server.set_response(&format!("{ROOT_URL}parts/category/1.json"), 200, r#"[ { "id": "res-10k", "name": "R_10K", "description": "Listing description" } ]"#);
    server.set_response(&format!("{ROOT_URL}parts/res-10k.json"), 200, r#"{ "id": "res-10k", "name": "R_10K", "fields": { "value": { "value": "10k" } } }"#);
    let mut plugin = plugin_on_fake_server(&server, false);
    let symbols = plugin.enumerate_symbol_lib(&settings_path().to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(text(&find(&symbols, "R_10K"), FieldId::Description), "Listing description");
}),
        ("a_description_field_is_not_blanked_by_an_empty_summary", || {
    let server = FakeServer::standard(ROOT_URL);
    server.set_response(&format!("{ROOT_URL}parts/category/1.json"), 200, r#"[ { "id": "res-10k", "name": "R_10K" } ]"#);
    server.set_response(
        &format!("{ROOT_URL}parts/res-10k.json"),
        200,
        r#"{ "id": "res-10k", "name": "R_10K", "fields": { "value": { "value": "10k" }, "description": { "value": "Field description", "visible": "False" } } }"#,
    );
    let mut plugin = plugin_on_fake_server(&server, false);
    let symbols = plugin.enumerate_symbol_lib(&settings_path().to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(text(&find(&symbols, "R_10K"), FieldId::Description), "Field description");
}),
    ];
    for &(label, case) in cases {
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(case)) {
            let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("panic");
            panic!("{label}: {message}");
        }
    }
}

#[test]
fn a_detail_record_fills_every_field() {
    let detail = json!({
        "id": "1",
        "name": "RC0603FR-0710KL",
        "symbolIdStr": "Device:R",
        "exclude_from_bom": "False",
        "exclude_from_board": "False",
        "exclude_from_sim": "True",
        "fields": {
            "footprint": { "value": "Resistor_SMD:R_0603_1608Metric", "visible": "False" },
            "datasheet": { "value": "www.kicad.org", "visible": "False" },
            "value": { "value": "10k" },
            "reference": { "value": "R" }
        }
    });
    let mut part = HttpLibPart::default();
    assert!(set_part_extended_data(&detail, None, &mut part));
    assert_eq!(part.symbol_id_str, "Device:R");
    assert!(part.exclude_from_sim);
    assert!(!part.exclude_from_bom);
    assert_eq!(part.fields.len(), 4);
    let value = part.fields.iter().find(|(name, _)| name == "value").expect("a value field");
    assert_eq!(value.1, ("10k".to_string(), true));
    let footprint = part.fields.iter().find(|(name, _)| name == "footprint").expect("a footprint field");
    assert_eq!(footprint.1, ("Resistor_SMD:R_0603_1608Metric".to_string(), false));
}

#[test]
fn a_listing_record_is_not_detailed() {
    let listing = json!({ "id": "1", "name": "RC0603FR-0710KL", "description": "10 kOhms resistor" });
    let mut part = HttpLibPart::default();
    assert!(!set_part_extended_data(&listing, None, &mut part));
    assert!(part.fields.is_empty());
}

#[test]
fn native_boolean_flags_are_accepted() {
    let detail = json!({
        "id": "1",
        "symbolIdStr": "Device:R",
        "exclude_from_bom": true,
        "fields": { "mpn": { "value": "RC0603FR-0710KL", "visible": false } }
    });
    let mut part = HttpLibPart::default();
    set_part_extended_data(&detail, None, &mut part);
    assert!(part.exclude_from_bom);
    let mpn = part.fields.iter().find(|(name, _)| name == "mpn").expect("an mpn field");
    assert!(!mpn.1.1);
}

fn write_httplib(directory: &std::path::Path, root_url: &str) -> PathBuf {
    let path = directory.join("unreachable.kicad_httplib");
    let contents = format!(
        "{{\n    \"meta\": {{ \"version\": 1.0 }},\n    \"name\": \"Test HTTP Library\",\n    \"source\": {{\n        \"type\": \"REST_API\",\n        \"api_version\": \"v1\",\n        \"root_url\": \"{root_url}\",\n        \"token\": \"\"\n    }}\n}}\n"
    );
    std::fs::write(&path, contents).expect("the settings file is written");
    path
}

#[test]
fn sub_library_queries_survive_a_lost_network() {
    let directory = crate::test_ref::scratch("http_lib_network_loss");
    let settings = write_httplib(&directory, "http://127.0.0.1:1/");
    let mut plugin = SchIoHttpLib::new();
    assert!(plugin.enumerate_symbol_lib(&settings.to_string_lossy(), false, &no_source).is_err());
    assert!(plugin.get_sub_library_names().is_empty());
    assert!(plugin.get_sub_library_description("anything").is_empty());
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn the_connection_reports_an_invalid_endpoint_on_a_lost_network() {
    let source = HttpLibSource { root_url: "http://127.0.0.1:1/v1/".to_string(), api_version: "v1".to_string(), ..HttpLibSource::default() };
    let conn = HttpLibConnection::new(&source, true);
    assert!(!conn.is_valid_endpoint());
    assert!(!conn.last_error().is_empty());
}

#[test]
fn live_backends_are_not_converted_to_a_symbol_file() {
    let directory = crate::test_ref::scratch("http_lib_convert_refused");
    let httplib = write_httplib(&directory, "http://127.0.0.1:1/");
    let dbl = directory.join("test.kicad_dbl");
    std::fs::write(
        &dbl,
        "{ \"meta\": { \"version\": 0 }, \"name\": \"Test DB\", \"source\": { \"type\": \"odbc\", \"dsn\": \"\", \"username\": \"\", \"password\": \"\", \"connection_string\": \"\" }, \"libraries\": [] }",
    )
    .expect("the settings file is written");

    for library in [httplib, dbl] {
        let output = directory.join(format!("{}.kicad_sym", library.file_stem().expect("a stem").to_string_lossy()));
        let job = Job::SymUpgrade(SymUpgrade {
            library_path: library.to_string_lossy().into_owned(),
            output_library_path: output.to_string_lossy().into_owned(),
            ..SymUpgrade::default()
        });
        let outcome = eeschema_jobs_handler::run(&job).expect("the library plugin table knows the file");
        assert_ne!(outcome.code, 0);
        assert!(!output.exists());
    }
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn a_symbol_library_table_is_rejected_by_the_conversion_and_writes_nothing() {
    let directory = crate::test_ref::scratch("http_lib_nested_table");
    let table = directory.join("kicad_qa_issue23291_sym_");
    std::fs::write(
        &table,
        "(sym_lib_table\n  (version 7)\n  (lib (name \"Device\") (type \"KiCad\") (uri \"${KICAD9_SYMBOL_DIR}/Device.kicad_sym\") (options \"\") (descr \"\"))\n)\n",
    )
    .expect("the table file is written");
    let output = directory.join("kicad_qa_issue23291_sym_.kicad_sym");

    let job = Job::SymUpgrade(SymUpgrade {
        library_path: table.to_string_lossy().into_owned(),
        output_library_path: output.to_string_lossy().into_owned(),
        ..SymUpgrade::default()
    });
    assert!(eeschema_jobs_handler::run(&job).is_none());
    let outcome = crate::jobs::upgrade::run(&job).expect("the upgrade job is handled");
    assert_ne!(outcome.code, 0);
    assert!(!output.exists());

    let migration = crate::library::migrate::migrate_symbol_library(&table, &output);
    assert!(!migration.done);
    assert!(!output.exists());
    let _ = std::fs::remove_dir_all(&directory);
}

trait ReadWrite: Read + Write {}

impl<T: Read + Write> ReadWrite for T {}

struct LocalServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalServer {
    fn start(responses: BTreeMap<String, String>) -> LocalServer {
        LocalServer::start_with(responses, None)
    }

    fn start_with(responses: BTreeMap<String, String>, acceptor: Option<native_tls::TlsAcceptor>) -> LocalServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port is available");
        let port = listener.local_addr().expect("the listener has an address").port();
        listener.set_nonblocking(true).expect("the listener is non-blocking");
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                let Ok((stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).expect("the stream is blocking");
                let mut stream: Box<dyn ReadWrite> = match &acceptor {
                    Some(acceptor) => match acceptor.accept(stream) {
                        Ok(secure) => Box::new(secure),
                        Err(_) => continue,
                    },
                    None => Box::new(stream),
                };
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => request.extend_from_slice(&chunk[..count]),
                    }
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                let target = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                let authorized = text.to_ascii_lowercase().contains("authorization: token secret");
                let reply = match responses.get(&target) {
                    _ if !authorized => "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    Some(body) if body.starts_with("redirect:") => {
                        format!("HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", &body["redirect:".len()..])
                    }
                    Some(body) if body.starts_with("chunked:") => {
                        let payload = &body["chunked:".len()..];
                        let (first, second) = payload.split_at(payload.len() / 2);
                        format!(
                            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n\r\n",
                            first.len(),
                            second.len()
                        )
                    }
                    Some(body) => format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()),
                    None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        LocalServer { port, stop, thread: Some(thread) }
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn the_default_transport_follows_redirects_and_reads_chunked_bodies() {
    let mut responses = BTreeMap::new();
    responses.insert("/old".to_string(), "redirect:/new".to_string());
    responses.insert("/new".to_string(), "chunked:{\"hello\": \"world\"}".to_string());
    responses.insert("/plain".to_string(), "{\"plain\": 1}".to_string());
    let server = LocalServer::start(responses);

    let (status, body) = get(&format!("http://127.0.0.1:{}/old", server.port), "secret").expect("the request succeeds");
    assert_eq!((status, body.as_str()), (200, "{\"hello\": \"world\"}"));
    let (status, body) = get(&format!("http://127.0.0.1:{}/plain", server.port), "secret").expect("the request succeeds");
    assert_eq!((status, body.as_str()), (200, "{\"plain\": 1}"));
    let (status, _) = get(&format!("http://127.0.0.1:{}/plain", server.port), "wrong").expect("the request succeeds");
    assert_eq!(status, 401);
    let (status, _) = get(&format!("http://127.0.0.1:{}/missing", server.port), "secret").expect("the request succeeds");
    assert_eq!(status, 404);
}

#[test]
fn a_library_loads_over_a_local_server_on_a_free_port() {
    let mut responses = BTreeMap::new();
    responses.insert("/v1/".to_string(), r#"{"categories": "categories.json", "parts": "parts"}"#.to_string());
    responses.insert("/v1/categories.json".to_string(), r#"[ { "id": "1", "name": "Resistors", "description": "Resistors" } ]"#.to_string());
    responses.insert("/v1/parts/category/1.json".to_string(), r#"[ { "id": "res-10k", "name": "R_10K", "description": "10 kOhms resistor" } ]"#.to_string());
    responses.insert(
        "/v1/parts/res-10k.json".to_string(),
        r#"{ "id": "res-10k", "name": "R_10K", "fields": { "value": { "value": "10k" }, "reference": { "value": "R" } } }"#.to_string(),
    );
    let server = LocalServer::start(responses);

    let directory = crate::test_ref::scratch("http_lib_local_server");
    let settings = directory.join("local.kicad_httplib");
    std::fs::write(
        &settings,
        format!(
            "{{ \"meta\": {{ \"version\": 1.0 }}, \"name\": \"Local\", \"source\": {{ \"type\": \"REST_API\", \"api_version\": \"v1\", \"root_url\": \"http://127.0.0.1:{}/\", \"token\": \"secret\" }} }}",
            server.port
        ),
    )
    .expect("the settings file is written");

    let mut plugin = SchIoHttpLib::new();
    let symbols = plugin.enumerate_symbol_lib(&settings.to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(symbols.len(), 1);
    assert_eq!(text(&symbols[0], FieldId::Value), "10k");
    assert_eq!(text(&symbols[0], FieldId::Description), "10 kOhms resistor");
    drop(server);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn the_default_transport_reads_a_reply_over_tls_from_a_local_server() {
    let identity = native_tls::Identity::from_pkcs12(include_bytes!("../../../../xtask/fixtures/http_lib/localhost.p12"), "kelvin").expect("the fixture identity loads");
    let acceptor = native_tls::TlsAcceptor::new(identity).expect("the acceptor is built");
    let mut responses = BTreeMap::new();
    responses.insert("/old".to_string(), "redirect:/new".to_string());
    responses.insert("/new".to_string(), "chunked:{\"secure\": true}".to_string());
    responses.insert("/plain".to_string(), "{\"plain\": 2}".to_string());
    let server = LocalServer::start_with(responses, Some(acceptor));

    let (status, body) = get(&format!("https://127.0.0.1:{}/old", server.port), "secret").expect("the request succeeds over TLS");
    assert_eq!((status, body.as_str()), (200, "{\"secure\": true}"));
    let (status, body) = get(&format!("https://localhost:{}/plain", server.port), "secret").expect("the request succeeds over TLS");
    assert_eq!((status, body.as_str()), (200, "{\"plain\": 2}"));
    let (status, _) = get(&format!("https://127.0.0.1:{}/plain", server.port), "wrong").expect("the request succeeds over TLS");
    assert_eq!(status, 401);
}
