use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::types::Value;

use crate::sch::common::LibId;
use crate::sch::lib_symbol::LibSymbol;

use super::connection::DatabaseConnection;
use super::odbc::OdbcBackend;
#[cfg(windows)]
use super::odbc::create_database_file;
use super::sch_io_database::SchIoDatabase;

struct FileDriver {
    name: &'static str,
    driver: &'static str,
    file: &'static str,
    database_key: &'static str,
    suffix: &'static str,
    text_type: &'static str,
    integer_type: &'static str,
    real_type: &'static str,
    extra: &'static str,
    server: &'static str,
    dsn: bool,
    open_quote: &'static str,
    close_quote: &'static str,
}

const ACCESS: FileDriver = FileDriver {
    name: "access",
    driver: "Microsoft Access Driver (*.mdb, *.accdb)",
    file: "parts.accdb",
    database_key: "Dbq",
    suffix: "",
    text_type: "TEXT(255)",
    integer_type: "LONG",
    real_type: "DOUBLE",
    extra: "",
    server: "",
    dsn: false,
    open_quote: "`",
    close_quote: "`",
};

const EXCEL: FileDriver = FileDriver {
    name: "excel",
    driver: "Microsoft Excel Driver (*.xls, *.xlsx, *.xlsm, *.xlsb)",
    file: "parts.xls",
    database_key: "Dbq",
    suffix: "$",
    text_type: "TEXT",
    integer_type: "LONG",
    real_type: "DOUBLE",
    extra: "DriverId=790;ReadOnly=0;",
    server: "",
    dsn: false,
    open_quote: "`",
    close_quote: "`",
};

const POSTGRES: FileDriver = FileDriver {
    name: "postgres",
    driver: "PostgreSQL Unicode",
    file: "",
    database_key: "Dbq",
    suffix: "",
    text_type: "VARCHAR(255)",
    integer_type: "INTEGER",
    real_type: "DOUBLE PRECISION",
    extra: "",
    server: "KELVIN_ODBC_POSTGRES",
    dsn: false,
    open_quote: "\"",
    close_quote: "\"",
};

const SQLITE: FileDriver = FileDriver {
    name: "sqlite",
    driver: "KELVIN_ODBC_SQLITE_DRIVER",
    file: "parts.db",
    database_key: "Database",
    suffix: "",
    text_type: "TEXT",
    integer_type: "INTEGER",
    real_type: "REAL",
    extra: "",
    server: "",
    dsn: false,
    open_quote: "\"",
    close_quote: "\"",
};

const MYSQL: FileDriver = FileDriver {
    name: "mysql",
    driver: "MySQL ODBC 8.0 Unicode Driver",
    file: "",
    database_key: "Dbq",
    suffix: "",
    text_type: "VARCHAR(255)",
    integer_type: "INT",
    real_type: "DOUBLE",
    extra: "",
    server: "KELVIN_ODBC_MYSQL",
    dsn: false,
    open_quote: "`",
    close_quote: "`",
};

const SQLSERVER: FileDriver = FileDriver {
    name: "sqlserver",
    driver: "ODBC Driver 17 for SQL Server",
    file: "",
    database_key: "Dbq",
    suffix: "",
    text_type: "NVARCHAR(255)",
    integer_type: "INT",
    real_type: "FLOAT",
    extra: "",
    server: "KELVIN_ODBC_SQLSERVER",
    dsn: false,
    open_quote: "[",
    close_quote: "]",
};

const SQLSERVER_DSN: FileDriver = FileDriver {
    name: "sqlserver_dsn",
    dsn: true,
    server: "KELVIN_ODBC_SQLSERVER_DSN",
    ..SQLSERVER
};

fn dblib_directory() -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/dblib")
}

fn forward(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn data_source(driver: &FileDriver) -> (String, String, String) {
    let value = std::env::var(driver.server).unwrap_or_default();
    let mut parts = value.splitn(3, '|').map(str::to_string);
    (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default())
}

fn connection_string(driver: &FileDriver, directory: &Path) -> String {
    if driver.dsn {
        return String::new();
    }
    if !driver.server.is_empty() {
        return std::env::var(driver.server).unwrap_or_default();
    }
    let name = if driver.name == "sqlite" { std::env::var(driver.driver).unwrap_or_default() } else { format!("{{{}}}", driver.driver) };
    format!("Driver={name};{}={};{}", driver.database_key, forward(&directory.join(driver.file)), driver.extra)
}

fn literal(driver: &FileDriver, value: &Value, text_column: bool) -> String {
    match value {
        Value::Null | Value::Blob(_) => "NULL".to_string(),
        Value::Integer(number) if text_column => format!("'{number}'"),
        Value::Real(number) if text_column => format!("'{number:?}'"),
        Value::Integer(number) => number.to_string(),
        Value::Real(number) => format!("{number:?}"),
        Value::Text(text) if text_column && driver.name == "sqlite" => format!("'{}'", text.chars().map(|character| if character as u32 > 0xFFFF { '?' } else { character }).collect::<String>().replace('\'', "''")),
        Value::Text(text) if text_column => format!("'{}'", text.replace('\'', "''")),
        Value::Text(text) => text.parse::<f64>().map_or("NULL".to_string(), |number| format!("{number:?}")),
    }
}

fn names(columns: &[&str]) -> BTreeSet<String> {
    columns.iter().map(|column| column.to_string()).collect()
}

fn no_source(_: &LibId) -> Option<LibSymbol> {
    None
}

fn quoted(driver: &FileDriver, name: &str) -> String {
    format!("{}{name}{}", driver.open_quote, driver.close_quote)
}

fn fill(backend: &OdbcBackend, driver: &FileDriver) -> Result<(), String> {
    let source = rusqlite::Connection::open_with_flags(dblib_directory().join("database.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    for table in ["Resistors", "Capacitors", "GeneratedTest"] {
        let mut statement = source.prepare(&format!("SELECT * FROM \"{table}\"")).map_err(|error| error.to_string())?;
        let columns: Vec<(String, String)> = statement.columns().map(|column| (column.name().to_string(), column.decl_type().unwrap_or("TEXT").to_ascii_lowercase())).collect();
        let kinds: Vec<&str> = columns
            .iter()
            .map(|(_, declared)| {
                if declared.contains("int") {
                    driver.integer_type
                } else if declared.contains("numeric") || declared.contains("double") || declared.contains("real") {
                    driver.real_type
                } else {
                    driver.text_type
                }
            })
            .collect();
        let definition: Vec<String> = columns.iter().zip(&kinds).map(|((name, _), kind)| format!("{} {kind}", quoted(driver, name))).collect();
        backend.execute(&format!("CREATE TABLE {} ({})", quoted(driver, table), definition.join(", ")))?;
        let list: Vec<String> = columns.iter().map(|(name, _)| quoted(driver, name)).collect();
        let mut rows = statement.query([]).map_err(|error| error.to_string())?;
        while let Some(row) = rows.next().map_err(|error| error.to_string())? {
            let values: Vec<String> = (0..columns.len()).map(|index| literal(driver, &row.get::<_, Value>(index).expect("the column is read"), kinds[index] == driver.text_type)).collect();
            backend.execute(&format!("INSERT INTO {} ({}) VALUES ({})", quoted(driver, table), list.join(", "), values.join(", ")))?;
        }
    }
    Ok(())
}

fn make(driver: &FileDriver, tag: &str) -> Option<PathBuf> {
    if !driver.server.is_empty() && std::env::var(driver.server).unwrap_or_default().is_empty() {
        println!("skipped: {} holds no connection string for a {} server", driver.server, driver.name);
        return None;
    }
    if driver.name == "sqlite" && std::env::var(driver.driver).unwrap_or_default().is_empty() {
        println!("skipped: {} holds no path of a SQLite ODBC driver", driver.driver);
        return None;
    }
    let directory = crate::test_ref::scratch(&format!("database-{}-{tag}", driver.name));
    #[cfg(windows)]
    if driver.name == "access" && !create_database_file(driver.driver, &format!("CREATE_DBV12={} General", directory.join(driver.file).to_string_lossy())) {
        println!("skipped: the driver {:?} does not create a database file here", driver.driver);
        return None;
    }
    let (dsn, user, password) = data_source(driver);
    let backend = match OdbcBackend::connect(&connection_string(driver, &directory), &dsn, &user, &password, 5) {
        Ok(backend) => backend,
        Err(message) => {
            assert!(driver.server.is_empty(), "{} names a server that does not answer: {message}", driver.server);
            println!("skipped: the driver {:?} is not usable here: {message}", driver.driver);
            return None;
        }
    };
    if !driver.server.is_empty() {
        for table in ["Resistors", "Capacitors", "GeneratedTest"] {
            let _ = backend.execute(&format!("DROP TABLE {}", quoted(driver, table)));
        }
    }
    if let Err(message) = fill(&backend, driver) {
        panic!("the test database for {:?} is not built: {message}", driver.driver);
    }
    drop(backend);
    Some(directory)
}

fn open_connection(driver: &FileDriver, directory: &Path, connect_now: bool) -> DatabaseConnection {
    if driver.dsn {
        let (dsn, user, password) = data_source(driver);
        return DatabaseConnection::with_dsn(&dsn, &user, &password, 5, connect_now);
    }
    DatabaseConnection::new(&connection_string(driver, directory), 5, connect_now)
}

fn table_name(driver: &FileDriver, table: &str) -> String {
    format!("{table}{}", driver.suffix)
}

fn library_file(driver: &FileDriver, directory: &Path, fixture: &str) -> PathBuf {
    let text = std::fs::read_to_string(dblib_directory().join(fixture)).expect("the fixture is read");
    let mut library: serde_json::Value = serde_json::from_str(&text).expect("the fixture is JSON");
    library["source"]["connection_string"] = serde_json::Value::String(connection_string(driver, directory));
    if driver.dsn {
        let (dsn, user, password) = data_source(driver);
        library["source"]["dsn"] = serde_json::Value::String(dsn);
        library["source"]["username"] = serde_json::Value::String(user);
        library["source"]["password"] = serde_json::Value::String(password);
    }
    for entry in library["libraries"].as_array_mut().expect("the fixture has libraries") {
        let table = entry["table"].as_str().expect("a library has a table").to_string();
        entry["table"] = serde_json::Value::String(table_name(driver, &table));
    }
    let path = directory.join(fixture);
    std::fs::write(&path, serde_json::to_string_pretty(&library).expect("the library is serialized")).expect("the library is written");
    path
}

fn connect_disconnect_and_select_one(driver: &FileDriver) {
    let Some(directory) = make(driver, "select") else { return };
    let mut dc = open_connection(driver, &directory, false);
    assert!(dc.connect(), "{}", dc.last_error());
    assert!(dc.is_connected());
    dc.disconnect();
    assert!(!dc.is_connected());
    assert!(dc.connect(), "{}", dc.last_error());
    dc.disconnect();

    assert!(dc.connect());
    let resistors = table_name(driver, "Resistors");
    let capacitors = table_name(driver, "Capacitors");
    assert!(dc.cache_table_info(&resistors, &names(&["Part ID", "MPN"]), &BTreeSet::new()), "{}", dc.last_error());
    assert!(dc.cache_table_info(&capacitors, &names(&["Part ID", "Cost"]), &BTreeSet::new()), "{}", dc.last_error());
    assert!(dc.is_connected());

    let result = dc.select_one(&resistors, ("Part ID", "RES-001")).expect("RES-001 is in Resistors");
    assert_eq!(result.get("MPN").map(String::as_str), Some("RC0603FR-0710KL"));
    let result = dc.select_one(&capacitors, ("Part ID", "CAP-003")).expect("CAP-003 is in Capacitors");
    assert_eq!(result.get("Cost").map(String::as_str), Some("1.95"));
    assert!(dc.select_one(&resistors, ("Part ID", "RES-NONE")).is_none());
    let _ = std::fs::remove_dir_all(&directory);
}

fn generated_columns_are_trusted(driver: &FileDriver) {
    let Some(directory) = make(driver, "generated") else { return };
    let mut dc = open_connection(driver, &directory, true);
    assert!(dc.is_connected(), "{}", dc.last_error());
    let table = table_name(driver, "GeneratedTest");
    assert!(dc.cache_table_info(&table, &names(&["part id", "value", "resistance", "fulldesc"]), &BTreeSet::new()), "{}", dc.last_error());
    let result = dc.select_one(&table, ("Part ID", "GEN-001")).expect("GEN-001 is in GeneratedTest");
    assert_eq!(result.get("FullDesc").map(String::as_str), Some("10K - 10000ohm"));
    assert_eq!(result.get("Value").map(String::as_str), Some("10K"));
    let _ = std::fs::remove_dir_all(&directory);
}

fn unchanged_data_reuses_the_cache(driver: &FileDriver) {
    let Some(directory) = make(driver, "cache") else { return };
    let path = library_file(driver, &directory, "qa_dblib.kicad_dbl");
    let mut plugin = SchIoDatabase::new();
    let first = plugin.enumerate_symbol_lib(&path.to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(first.len(), 584);
    plugin.settings.as_mut().expect("settings are loaded").cache.max_age = 0;
    let second = plugin.enumerate_symbol_lib(&path.to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(first.len(), second.len());
    for symbol in &second {
        assert!(first.iter().any(|candidate| Arc::ptr_eq(candidate, symbol)));
    }
    let _ = std::fs::remove_dir_all(&directory);
}

macro_rules! cases {
    ($module:ident, $driver:expr $(, $ignore:literal)?) => {
        mod $module {
            $(#[ignore = $ignore])?
            #[test]
            fn connect_disconnect_and_select_one() {
                super::connect_disconnect_and_select_one(&$driver);
            }

            $(#[ignore = $ignore])?
            #[test]
            fn generated_columns_are_trusted() {
                super::generated_columns_are_trusted(&$driver);
            }

            $(#[ignore = $ignore])?
            #[test]
            fn unchanged_data_reuses_the_cache() {
                super::unchanged_data_reuses_the_cache(&$driver);
            }

        }
    };
}

#[cfg(windows)]
cases!(access, super::ACCESS);
#[cfg(windows)]
cases!(excel, super::EXCEL);
cases!(sqlite, super::SQLITE);
cases!(postgres, super::POSTGRES);
cases!(mysql, super::MYSQL);
cases!(sqlserver, super::SQLSERVER, "needs a SQL Server: KELVIN_ODBC_SQLSERVER holds a connection string");
cases!(sqlserver_dsn, super::SQLSERVER_DSN, "needs a SQL Server and a data source name: KELVIN_ODBC_SQLSERVER_DSN holds name|user|password");

#[test]
#[ignore = "needs a SQL Server: KELVIN_ODBC_SQLSERVER holds a connection string"]
fn sqlserver_column_types_print_as_kicad_prints_them() {
    let Some(directory) = make(&SQLSERVER, "types") else { return };
    let backend = OdbcBackend::connect(&connection_string(&SQLSERVER, &directory), "", "", "", 5).expect("the server answers");
    let _ = backend.execute("DROP TABLE [KelvinTypes]");
    backend
        .execute("CREATE TABLE [KelvinTypes] ([Key] NVARCHAR(20), [Dec] DECIMAL(12,3), [Real] REAL, [Flt] FLOAT, [Num] INT, [Flag] BIT, [Day] DATE, [Long] NVARCHAR(MAX), [Missing] FLOAT)")
        .expect("the table is created");
    backend
        .execute("INSERT INTO [KelvinTypes] VALUES ('A', 12.5, 0.1, 1234567.891, 42, 1, '2026-11-24', N'10k \u{3a9}', NULL)")
        .expect("the row is inserted");
    drop(backend);
    let mut dc = open_connection(&SQLSERVER, &directory, true);
    assert!(dc.is_connected(), "{}", dc.last_error());
    let columns = names(&["Key", "Dec", "Real", "Flt", "Num", "Flag", "Day", "Long", "Missing"]);
    assert!(dc.cache_table_info("KelvinTypes", &columns, &BTreeSet::new()), "{}", dc.last_error());
    let row = dc.select_one("KelvinTypes", ("Key", "A")).expect("the row is read");
    let get = |name: &str| row.get(name).map(String::as_str);
    assert_eq!(get("Dec"), Some("12.5"));
    assert_eq!(get("Real"), Some("0.1"));
    assert_eq!(get("Flt"), Some("1.23457E+06"));
    assert_eq!(get("Num"), Some("42"));
    assert_eq!(get("Flag"), Some("1"));
    assert_eq!(get("Day"), Some("2026-11-24"));
    assert_eq!(get("Long"), Some("10k \u{3a9}"));
    assert_eq!(get("Missing"), Some(""));
    let all = dc.select_all("KelvinTypes", "Key").expect("the table is read");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].get("Flt").map(String::as_str), Some("1.23457E+06"));
    let backend = OdbcBackend::connect(&connection_string(&SQLSERVER, &directory), "", "", "", 5).expect("the server answers");
    let _ = backend.execute("DROP TABLE [KelvinTypes]");
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(windows)]
#[test]
fn dbase_a_folder_of_dbf_tables_connects_and_selects_one() {
    let directory = crate::test_ref::scratch("database-dbase");
    let driver = "Microsoft Access dBASE Driver (*.dbf, *.ndx, *.mdx)";
    let connection_string = format!("Driver={{{driver}}};Dbq={};DriverId=277;", forward(&directory));
    let backend = match OdbcBackend::connect(&connection_string, "", "", "", 5) {
        Ok(backend) => backend,
        Err(message) => {
            println!("skipped: the driver {driver:?} is not usable here: {message}");
            return;
        }
    };
    backend.execute("CREATE TABLE Parts (PartID CHAR(20), MPN CHAR(40), Cost FLOAT)").expect("the table is created");
    backend.execute("INSERT INTO Parts (PartID, MPN, Cost) VALUES ('CAP-003', 'C0603C104K', 1.95)").expect("the row is inserted");
    backend.execute("INSERT INTO Parts (PartID, MPN, Cost) VALUES ('RES-001', 'RC0603FR-0710KL', 0.1)").expect("the row is inserted");
    drop(backend);

    let mut dc = DatabaseConnection::new(&connection_string, 5, false);
    assert!(dc.connect(), "{}", dc.last_error());
    assert!(dc.cache_table_info("PARTS", &names(&["PARTID", "MPN", "COST"]), &BTreeSet::new()), "{}", dc.last_error());
    let result = dc.select_one("PARTS", ("PARTID", "CAP-003")).expect("CAP-003 is in PARTS");
    assert_eq!(result.get("MPN").map(String::as_str), Some("C0603C104K"));
    assert_eq!(result.get("COST").map(String::as_str), Some("1.95"));
    assert!(dc.select_one("PARTS", ("PARTID", "NONE")).is_none(), "{}", dc.last_error());
    assert_eq!(dc.select_all("PARTS", "PARTID").expect("the table is read").len(), 2);
    let _ = std::fs::remove_dir_all(&directory);
}
