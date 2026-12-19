use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::action::hotkeys_basic::{MD_ALT, MD_ALTGR, MD_CTRL, MD_META, MD_SHIFT, MD_SUPER, WXK_NAMES};

const SOURCES: [(&str, &str); 8] = [
    ("common/tool/actions.cpp", "Common"),
    ("pcbnew/tools/pcb_actions.cpp", "Pcbnew"),
    ("eeschema/tools/sch_actions.cpp", "Eeschema"),
    ("gerbview/tools/gerbview_actions.cpp", "GerbView"),
    ("pagelayout_editor/tools/pl_actions.cpp", "PlEditor"),
    ("kicad/tools/kicad_manager_actions.cpp", "KicadManager"),
    ("3d-viewer/3d_viewer/tools/eda_3d_actions.cpp", "Viewer3d"),
    ("cvpcb/tools/cvpcb_actions.cpp", "Cvpcb"),
];

const MAC_MACROS: [&str; 3] = ["__WXMAC__", "__APPLE__", "__WXOSX_MAC__"];
const DIRECT_LAYER_GROUP: &str = "pcbnew.Control.DirectLayerActions";

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Char(i32),
    Num(i32),
    Punct(char),
    If(String),
    Else,
    Endif,
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    start: usize,
    end: usize,
}

fn directive(line: &str) -> Option<Tok> {
    let line = line.split("//").next().unwrap().trim();
    let body = line.strip_prefix('#').unwrap().trim_start();
    let (word, rest) = body.split_once(|c: char| !c.is_alphanumeric()).unwrap_or((body, ""));
    let rest = rest.trim();
    match word {
        "include" | "undef" | "define" | "pragma" => None,
        "ifdef" => Some(Tok::If(rest.to_string())),
        "if" => {
            let condition = rest.strip_prefix("defined").unwrap_or_else(|| panic!("unsupported #if {rest}"));
            Some(Tok::If(condition.trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace()).to_string()))
        }
        "else" => Some(Tok::Else),
        "endif" => Some(Tok::Endif),
        _ => panic!("unsupported directive {line}"),
    }
}

fn lex(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line_start = true;

    while i < bytes.len() {
        let c = bytes[i];
        let start = i;

        if c == b'\n' {
            line_start = true;
            i += 1;
        } else if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'#' && line_start {
            let mut end = i;
            while end < bytes.len() && bytes[end] != b'\n' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(bytes.len());
            if let Some(tok) = directive(&src[i..end]) {
                tokens.push(Token { tok, start, end });
            }
            i = end;
        } else if src[i..].starts_with("//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if src[i..].starts_with("/*") {
            i += src[i..].find("*/").expect("unterminated comment") + 2;
        } else if c == b'"' || c == b'\'' {
            line_start = false;
            let mut value = String::new();
            i += 1;
            while bytes[i] != c {
                if bytes[i] == b'\\' {
                    i += 1;
                    value.push(match bytes[i] {
                        b'n' => '\n',
                        b't' => '\t',
                        b'\\' => '\\',
                        b'"' => '"',
                        b'\'' => '\'',
                        other => panic!("unsupported escape \\{}", other as char),
                    });
                    i += 1;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    value.push(ch);
                    i += ch.len_utf8();
                }
            }
            i += 1;
            let tok = if c == b'"' {
                Tok::Str(value)
            } else {
                let mut chars = value.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) => Tok::Char(ch as i32),
                    _ => panic!("bad character literal {value:?}"),
                }
            };
            tokens.push(Token { tok, start, end: i });
        } else if c.is_ascii_alphabetic() || c == b'_' {
            line_start = false;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Token { tok: Tok::Ident(src[start..i].to_string()), start, end: i });
        } else if c.is_ascii_digit() {
            line_start = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            tokens.push(Token { tok: Tok::Num(src[start..i].parse().unwrap()), start, end: i });
        } else {
            line_start = false;
            i += src[i..].chars().next().unwrap().len_utf8();
            tokens.push(Token { tok: Tok::Punct(src[start..i].chars().next().unwrap()), start, end: i });
        }
    }

    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Branch {
    Both,
    Mac,
    Other,
}

#[derive(Debug)]
struct Call {
    method: String,
    branch: Branch,
    template: Option<String>,
    args: Vec<Token>,
    text: String,
}

fn parse_call(src: &str, tokens: &[Token], mut i: usize, branch: Branch) -> (Call, usize) {
    assert_eq!(tokens[i].tok, Tok::Punct('.'));
    let Tok::Ident(method) = tokens[i + 1].tok.clone() else { panic!("method name expected at {}", tokens[i + 1].start) };
    i += 2;

    let mut template = None;
    if tokens[i].tok == Tok::Punct('<') {
        let (first, mut depth) = (i + 1, 1);
        i += 1;
        while depth > 0 {
            match tokens[i].tok {
                Tok::Punct('<') => depth += 1,
                Tok::Punct('>') => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        template = Some(src[tokens[first].start..tokens[i - 2].end].to_string());
    }

    assert_eq!(tokens[i].tok, Tok::Punct('('), "{method}: argument list expected");
    i += 1;
    let (first, mut depth) = (i, 1);
    while depth > 0 {
        match tokens[i].tok {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    let args = tokens[first..i - 1].to_vec();
    let text = match (args.first(), args.last()) {
        (Some(a), Some(b)) => src[a.start..b.end].split_whitespace().collect::<Vec<_>>().join(" "),
        _ => String::new(),
    };

    (Call { method, branch, template, args, text }, i)
}

fn extract_actions(src: &str, tokens: &[Token]) -> Vec<Vec<Call>> {
    let mut actions = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        let starts_chain = tokens[i].tok == Tok::Ident("TOOL_ACTION_ARGS".to_string())
            && tokens.get(i + 1).map(|t| &t.tok) == Some(&Tok::Punct('('))
            && tokens.get(i + 2).map(|t| &t.tok) == Some(&Tok::Punct(')'));
        if !starts_chain {
            i += 1;
            continue;
        }

        i += 3;
        let mut calls = Vec::new();
        let mut branches: Vec<(bool, bool)> = Vec::new();

        loop {
            match &tokens[i].tok {
                Tok::If(condition) => {
                    assert!(
                        MAC_MACROS.contains(&condition.as_str()) && branches.is_empty(),
                        "unsupported condition {condition}"
                    );
                    branches.push((true, false));
                    i += 1;
                }
                Tok::Else => {
                    branches.last_mut().expect("#else without #if").1 = true;
                    i += 1;
                }
                Tok::Endif => {
                    branches.pop().expect("#endif without #if");
                    i += 1;
                }
                Tok::Punct('.') => {
                    let branch = match branches.last() {
                        None => Branch::Both,
                        Some((_, false)) => Branch::Mac,
                        Some((_, true)) => Branch::Other,
                    };
                    let (call, next) = parse_call(src, tokens, i, branch);
                    calls.push(call);
                    i = next;
                }
                Tok::Punct(')') => {
                    assert!(branches.is_empty(), "unbalanced conditional");
                    i += 1;
                    break;
                }
                other => panic!("unexpected {other:?} at byte {}", tokens[i].start),
            }
        }

        actions.push(calls);
    }

    actions
}

fn evaluate_string(tokens: &[Token]) -> String {
    let mut text = String::new();
    for token in tokens {
        match &token.tok {
            Tok::Str(part) => text.push_str(part),
            Tok::Ident(wrapper) if ["_", "_HKI", "wxS", "wxT"].contains(&wrapper.as_str()) => {}
            Tok::Punct('(' | ')') => {}
            other => panic!("unsupported string expression token {other:?}"),
        }
    }
    text
}

fn md_value(name: &str) -> Option<i32> {
    Some(match name {
        "MD_SHIFT" => MD_SHIFT,
        "MD_CTRL" => MD_CTRL,
        "MD_ALT" => MD_ALT,
        "MD_SUPER" => MD_SUPER,
        "MD_META" => MD_META,
        "MD_ALTGR" => MD_ALTGR,
        _ => return None,
    })
}

fn evaluate_term(tokens: &[Token]) -> (i32, &[Token]) {
    let rest = &tokens[1..];
    match &tokens[0].tok {
        Tok::Char(value) | Tok::Num(value) => (*value, rest),
        Tok::Ident(name) if name == "static_cast" => {
            assert_eq!(
                tokens[1..5].iter().map(|t| t.tok.clone()).collect::<Vec<_>>(),
                [Tok::Punct('<'), Tok::Ident("int".into()), Tok::Punct('>'), Tok::Punct('(')]
            );
            let (value, rest) = evaluate_sum(&tokens[5..]);
            assert_eq!(rest[0].tok, Tok::Punct(')'));
            (value, &rest[1..])
        }
        Tok::Ident(name) => {
            let value = md_value(name)
                .or_else(|| WXK_NAMES.iter().find(|(known, _)| known == name).map(|(_, value)| *value))
                .unwrap_or_else(|| panic!("unresolved key name {name}"));
            (value, rest)
        }
        Tok::Punct('(') => {
            let (value, rest) = evaluate_sum(rest);
            assert_eq!(rest[0].tok, Tok::Punct(')'));
            (value, &rest[1..])
        }
        other => panic!("unresolved key expression token {other:?}"),
    }
}

fn evaluate_sum(tokens: &[Token]) -> (i32, &[Token]) {
    let (mut value, mut rest) = evaluate_term(tokens);
    while rest.first().map(|t| &t.tok) == Some(&Tok::Punct('+')) {
        let (term, next) = evaluate_term(&rest[1..]);
        value += term;
        rest = next;
    }
    (value, rest)
}

fn evaluate_key(tokens: &[Token]) -> i32 {
    let (value, rest) = evaluate_sum(tokens);
    assert!(rest.is_empty(), "unresolved hotkey expression");
    value
}

fn identifiers_after(tokens: &[Token], scope: &str) -> Vec<String> {
    let mut found = Vec::new();
    for window in tokens.windows(4) {
        if window[0].tok == Tok::Ident(scope.to_string()) && window[1].tok == Tok::Punct(':') && window[2].tok == Tok::Punct(':') {
            if let Tok::Ident(name) = &window[3].tok {
                found.push(name.clone());
            }
        }
    }
    found
}

fn enum_name(call: &Call, table: &[(&str, &str)]) -> String {
    let [Token { tok: Tok::Ident(name), .. }] = &call.args[..] else {
        panic!("{}: unsupported argument {}", call.method, call.text)
    };
    table.iter().find(|(source, _)| source == name).unwrap_or_else(|| panic!("unknown {name}")).1.to_string()
}

fn emit_row(source: &str, calls: &[Call], pcb_source: &str) -> String {
    let find = |method: &str, branch: Branch| {
        let mut matching = calls.iter().filter(|call| call.method == method && call.branch == branch);
        let call = matching.next();
        assert!(matching.next().is_none(), "{method} appears twice");
        call
    };
    let default_of = |method: &str| {
        let both = find(method, Branch::Both);
        let other = find(method, Branch::Other);
        assert!(both.is_none() || other.is_none(), "{method} in both branches");
        both.or(other)
    };

    const KNOWN: [&str; 15] = [
        "Name", "FriendlyName", "Scope", "DefaultHotkey", "DefaultHotkeyAlt", "LegacyHotkeyName", "MenuText", "Tooltip",
        "Description", "Icon", "Flags", "Parameter", "UIId", "Group", "ToolbarState",
    ];
    for call in calls {
        assert!(KNOWN.contains(&call.method.as_str()), "unknown builder call {}", call.method);
        let may_vary = ["DefaultHotkey", "FriendlyName", "Tooltip"].contains(&call.method.as_str());
        assert!(call.branch != Branch::Mac || (may_vary && find(&call.method, Branch::Other).is_some()), "{} varies by platform", call.method);
    }

    let text = |method: &str| default_of(method).map(|call| evaluate_string(&call.args));
    let mac_text = |method: &str| find(method, Branch::Mac).map(|call| evaluate_string(&call.args));
    let key = |method: &str, branch: Option<Branch>| match branch {
        Some(branch) => find(method, branch).map(|call| evaluate_key(&call.args)),
        None => default_of(method).map(|call| evaluate_key(&call.args)),
    };

    let name = text("Name").expect("action without a name");
    let scope = enum_name(
        default_of("Scope").unwrap_or_else(|| panic!("{name}: no scope")),
        &[("AS_CONTEXT", "Context"), ("AS_ACTIVE", "Active"), ("AS_GLOBAL", "Global")],
    );

    let mut fields = vec![
        format!("name: {name:?}"),
        format!("source: ActionSource::{source}"),
        format!("scope: ActionScope::{scope}"),
    ];

    let mut push = |field: &str, value: Option<String>| {
        if let Some(value) = value {
            fields.push(format!("{field}: {value}"));
        }
    };

    push("default_hotkey", key("DefaultHotkey", None).map(|v| v.to_string()));
    push("default_hotkey_mac", key("DefaultHotkey", Some(Branch::Mac)).map(|v| format!("Some({v})")));
    push("default_hotkey_alt", key("DefaultHotkeyAlt", None).map(|v| v.to_string()));
    push("legacy_hotkey_name", text("LegacyHotkeyName").map(|v| format!("{v:?}")));
    push("friendly_name", text("FriendlyName").map(|v| format!("{v:?}")));
    push("friendly_name_mac", mac_text("FriendlyName").map(|v| format!("Some({v:?})")));
    push("tooltip", text("Tooltip").map(|v| format!("{v:?}")));
    push("tooltip_mac", mac_text("Tooltip").map(|v| format!("Some({v:?})")));
    push("menu_text", text("MenuText").map(|v| format!("Some({v:?})")));
    push("description", text("Description").map(|v| format!("Some({v:?})")));

    push(
        "icon",
        default_of("Icon").map(|call| {
            let [icon] = identifiers_after(&call.args, "BITMAPS").try_into().unwrap_or_else(|_| panic!("{name}: bad icon"));
            format!("Some({icon:?})")
        }),
    );
    push(
        "flags",
        default_of("Flags").map(|call| {
            let flag = enum_name(call, &[("AF_NONE", "None"), ("AF_ACTIVATE", "Activate"), ("AF_NOTIFY", "Notify")]);
            format!("ActionFlags::{flag}")
        }),
    );
    push(
        "toolbar_state",
        default_of("ToolbarState").map(|call| {
            let states: Vec<String> = identifiers_after(&call.args, "TOOLBAR_STATE")
                .iter()
                .map(|state| match state.as_str() {
                    "HIDDEN" => "ToolbarState::Hidden",
                    "TOGGLE" => "ToolbarState::Toggle",
                    "CANCEL" => "ToolbarState::Cancel",
                    other => panic!("{name}: toolbar state {other}"),
                })
                .map(String::from)
                .collect();
            format!("&[{}]", states.join(", "))
        }),
    );
    push(
        "ui_id",
        default_of("UIId").map(|call| match &call.args[..] {
            [Token { tok: Tok::Ident(id), .. }] => format!("Some({id:?})"),
            _ => panic!("{name}: bad UIId"),
        }),
    );
    push(
        "group",
        default_of("Group").map(|call| {
            assert_eq!(call.text, "PCB_ACTIONS::layerDirectSwitchActions()", "{name}: unknown group");
            assert!(pcb_source.contains(&format!("{DIRECT_LAYER_GROUP:?}")));
            format!("Some({DIRECT_LAYER_GROUP:?})")
        }),
    );
    push("parameter_type", default_of("Parameter").and_then(|call| call.template.clone()).map(|v| format!("Some({v:?})")));
    push(
        "parameter",
        default_of("Parameter").map(|call| {
            assert!(!call.text.contains("//"), "{name}: comment inside parameter");
            format!("Some({:?})", call.text)
        }),
    );

    format!("    Action {{ {}, ..Action::EMPTY }},", fields.join(", "))
}

fn generate(read: impl Fn(&str) -> String) -> (String, Vec<(&'static str, usize)>) {
    let pcb_source = read("pcbnew/tools/pcb_actions.cpp");
    let mut rows = Vec::new();
    let mut counts = Vec::new();

    for (path, source) in SOURCES {
        let text = if path.starts_with("pcbnew") { pcb_source.clone() } else { read(path) };
        let actions = extract_actions(&text, &lex(&text));
        counts.push((path, actions.len()));
        rows.extend(actions.iter().map(|calls| emit_row(source, calls, &pcb_source)));
    }

    let paths: Vec<&str> = SOURCES.iter().map(|(path, _)| *path).collect();
    let mut out = format!("// Port of KiCad 10.0.8 {}. Generated by cargo xtask gen-actions.\n\n", paths.join(", "));
    out.push_str("use super::tool_action::{Action, ActionFlags, ActionScope, ActionSource, ToolbarState};\n\n");
    out.push_str("#[rustfmt::skip]\npub static ACTIONS: &[Action] = &[\n");
    for row in &rows {
        out.push_str(row);
        out.push('\n');
    }
    out.push_str("];\n");
    (out, counts)
}

pub fn gen_actions() -> ExitCode {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let (table, counts) = generate(|path| {
        fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}")).replace("\r\n", "\n")
    });

    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../crates/engine/src/action/table.rs");
    fs::write(&target, table).unwrap_or_else(|e| panic!("{}: {e}", target.display()));

    for (path, count) in &counts {
        println!("{count:4} {path}");
    }
    println!("{:4} total", counts.iter().map(|(_, count)| count).sum::<usize>());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNIPPET: &str = r#"
#undef _
#define _(s) s
TOOL_ACTION A::first( TOOL_ACTION_ARGS()
        .Name( "app.Tool.first" )
        .Scope( AS_GLOBAL )
#ifdef __WXMAC__
        .DefaultHotkey( MD_ALT + 'Z' )
        .FriendlyName( _( "Reveal" ) )
#else
        .DefaultHotkey( MD_CTRL + MD_SHIFT + static_cast<int>( WXK_F3 ) )
        .FriendlyName( _( "Browse "
                          "files" ) )   // comment
#endif
        .Tooltip( _( "Say \"hi\"\n" ) )
        .Flags( AF_ACTIVATE )
        .ToolbarState( { TOOLBAR_STATE::TOGGLE, TOOLBAR_STATE::CANCEL } )
        .Parameter<int>( -1 ) );   // trailing

TOOL_ACTION A:: second( TOOL_ACTION_ARGS()
        .Name( "app.Tool.second" )
        .Scope( AS_CONTEXT )
        .DefaultHotkey( '`' )
        .Icon( BITMAPS::refresh )
        .UIId( wxID_CUT ) );
"#;

    #[test]
    fn rows_keep_every_builder_value_and_both_platform_branches() {
        let actions = extract_actions(SNIPPET, &lex(SNIPPET));
        assert_eq!(actions.len(), 2);
        let first = emit_row("Common", &actions[0], "");
        assert_eq!(
            first,
            "    Action { name: \"app.Tool.first\", source: ActionSource::Common, scope: ActionScope::Global, \
default_hotkey: 12630, default_hotkey_mac: Some(16474), friendly_name: \"Browse files\", \
friendly_name_mac: Some(\"Reveal\"), tooltip: \"Say \\\"hi\\\"\\n\", flags: ActionFlags::Activate, \
toolbar_state: &[ToolbarState::Toggle, ToolbarState::Cancel], parameter_type: Some(\"int\"), \
parameter: Some(\"-1\"), ..Action::EMPTY },"
        );
        let second = emit_row("Common", &actions[1], "");
        assert!(second.contains("default_hotkey: 96,") && second.contains("icon: Some(\"refresh\")"));
        assert!(second.contains("scope: ActionScope::Context") && second.contains("ui_id: Some(\"wxID_CUT\")"));
    }

    #[test]
    #[should_panic(expected = "unresolved key name WXK_NOPE")]
    fn an_unresolved_hotkey_expression_stops_the_generator() {
        let source = "TOOL_ACTION A::x( TOOL_ACTION_ARGS().Name( \"a.b\" ).Scope( AS_GLOBAL ).DefaultHotkey( WXK_NOPE ) );";
        let actions = extract_actions(source, &lex(source));
        emit_row("Common", &actions[0], "");
    }
}
