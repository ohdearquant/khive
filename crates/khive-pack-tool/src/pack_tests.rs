use std::collections::BTreeSet;

use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, VerbRegistry, VerbRegistryBuilder};
use serde_json::{json, Value};

use crate::vocab::TOOL_HANDLERS;

fn registry() -> VerbRegistry {
    let rt = KhiveRuntime::memory().unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(crate::ToolPack::new(rt.clone()));
    let registry = builder.build().unwrap();
    registry.apply_schema_plans(rt.backend());
    rt.install_edge_rules(registry.all_edge_rules());
    registry
}

async fn listed(registry: &VerbRegistry) -> usize {
    registry.dispatch("tool.list", json!({})).await.unwrap()["tools"]
        .as_array()
        .unwrap()
        .len()
}

/// `trust_origin` is not an argument of tool.register: it is refused by name,
/// the refusal lists the accepted arguments (`trust` among them), and nothing
/// is written. The same call spelled with `trust` registers the row.
#[tokio::test]
async fn register_refuses_an_undeclared_argument_and_writes_nothing() {
    let registry = registry();
    let error = registry
        .dispatch(
            "tool.register",
            json!({"name": "x", "source": "mcp:example", "trust_origin": "marketplace"}),
        )
        .await
        .expect_err("an undeclared argument must be refused")
        .to_string();
    assert!(
        error.contains("tool.register: unknown parameter \"trust_origin\""),
        "{error}"
    );
    assert!(
        error.contains("accepted: name, kind, description"),
        "{error}"
    );
    assert!(error.contains("trust"), "{error}");
    assert_eq!(listed(&registry).await, 0);

    registry
        .dispatch(
            "tool.register",
            json!({"name": "x", "source": "mcp:example", "trust": "marketplace"}),
        )
        .await
        .unwrap();
    assert_eq!(listed(&registry).await, 1);
}

/// Every tool verb refuses an invented argument, even with its required
/// arguments present. `tool.unregister`, `tool.correct_source` and
/// `tool.restore` keep their own refusal; every other one names the argument.
#[tokio::test]
async fn every_tool_verb_refuses_an_invented_argument() {
    let registry = registry();
    for handler in TOOL_HANDLERS.iter() {
        let mut args = serde_json::Map::new();
        for param in handler.params.iter().filter(|param| param.required) {
            args.insert(param.name.to_owned(), Value::String("x".into()));
        }
        args.insert("zz_invented".into(), json!(1));
        let error = registry
            .dispatch(handler.name, Value::Object(args))
            .await
            .expect_err(handler.name)
            .to_string();
        if matches!(
            handler.name,
            "tool.unregister" | "tool.correct_source" | "tool.restore"
        ) {
            assert!(error.contains("accepts only"), "{}: {error}", handler.name);
        } else {
            assert!(
                error.contains(&format!(
                    "{}: unknown parameter \"zz_invented\"",
                    handler.name
                )),
                "{}: {error}",
                handler.name
            );
        }
    }
}

/// `help=false` asks for the verb itself, and `namespace` is the argument the
/// registry resolves before dispatch: every tool verb accepts both. A
/// registration made with them is written. A `help` value that is not a
/// boolean is refused by name and writes nothing.
#[tokio::test]
async fn every_tool_verb_accepts_help_false_and_namespace() {
    let registry = registry();
    for handler in TOOL_HANDLERS.iter() {
        let mut args = serde_json::Map::new();
        for param in handler.params.iter().filter(|param| param.required) {
            args.insert(param.name.to_owned(), Value::String("x".into()));
        }
        args.insert("help".into(), json!(false));
        args.insert("namespace".into(), json!("local"));
        if let Err(error) = registry.dispatch(handler.name, Value::Object(args)).await {
            let error = error.to_string();
            assert!(
                !error.contains("unknown parameter")
                    && !error.contains("accepts only")
                    && !error.contains("help"),
                "{}: {error}",
                handler.name
            );
        }
    }

    let registry = self::registry();
    let error = registry
        .dispatch("tool.register", json!({"name": "y", "help": "no"}))
        .await
        .expect_err("a help value that is not a boolean must be refused")
        .to_string();
    assert!(error.contains("tool.register: help must be"), "{error}");
    registry
        .dispatch(
            "tool.register",
            json!({"name": "x", "source": "mcp:example", "help": false, "namespace": "local"}),
        )
        .await
        .unwrap();
    let listed = registry
        .dispatch("tool.list", json!({"help": false, "namespace": "local"}))
        .await
        .unwrap();
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["x"]);
}

/// The handler sources the dispatch match reaches. A handler is looked up here
/// by name, so a handler moved to another file fails the lookup rather than
/// being skipped.
const HANDLER_SOURCES: [&str; 6] = [
    include_str!("handlers.rs"),
    include_str!("handlers/body_read.rs"),
    include_str!("handlers/unregister.rs"),
    include_str!("handlers/correct_source.rs"),
    include_str!("handlers/restore.rs"),
    include_str!("handlers/call.rs"),
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Drop whole-line comments and every whitespace run that does not separate two
/// identifier characters, so a read split across lines (`params` then
/// `.get("tools")` on the next) is one run of text.
fn normalized(source: &str) -> String {
    let lines: Vec<&str> = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect();
    let mut out = String::new();
    let mut space = false;
    for c in lines.join("\n").chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && out.ends_with(is_word) && is_word(c) {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

/// For each byte of `text`, whether it lies inside a string literal.
fn in_string_literal(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let mut inside = vec![false; bytes.len()];
    let (mut i, mut open) = (0, false);
    while i < bytes.len() {
        if open {
            inside[i] = true;
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                inside[i + 1] = true;
                i += 2;
                continue;
            }
            open = bytes[i] != b'"';
        } else if bytes[i] == b'\'' && bytes.get(i + 2) == Some(&b'\'') {
            i += 3;
            continue;
        } else if bytes[i] == b'\'' && bytes.get(i + 1) == Some(&b'\\') {
            i += 4;
            continue;
        } else if bytes[i] == b'"' {
            open = true;
            inside[i] = true;
        }
        i += 1;
    }
    inside
}

/// The handler function the dispatch match calls for `verb`.
fn dispatched_handler(verb: &str) -> String {
    let source = normalized(include_str!("pack.rs"));
    let arm = format!("\"{verb}\"=>handlers::");
    let start = source
        .find(&arm)
        .unwrap_or_else(|| panic!("{verb} has no dispatch arm"))
        + arm.len();
    source[start..].split('(').next().unwrap().to_owned()
}

/// The normalized text of handler `name`, from its signature to the closing
/// brace at the start of a line.
fn handler_body(name: &str) -> String {
    let signature = format!("async fn {name}(");
    let found: Vec<String> = HANDLER_SOURCES
        .iter()
        .filter_map(|source| {
            let start = source.find(&signature)?;
            let end = start + source[start..].find("\n}\n")?;
            Some(normalized(&source[start..end]))
        })
        .collect();
    assert_eq!(found.len(), 1, "handler {name} must be defined once");
    found.into_iter().next().unwrap()
}

/// Every key `body` reads from the request by name. The request is the
/// `params` argument and any alias bound by `let NAME = params.as_object()`.
/// A read is `(&params, "key"` (the `req_str`, `opt_str`, `opt_i64`,
/// `opt_str_list` and `opt_u32` helpers) or `.get("key")` on the request; the
/// binding `params: Value` and listing an alias's keys are allowed. Any other
/// use of the request fails, so a read in a form this does not parse cannot
/// pass unseen.
fn read_keys(verb: &str, body: &str) -> BTreeSet<String> {
    let literal = |rest: &str, prefix: &str| -> Option<String> {
        let tail = rest.strip_prefix(prefix)?;
        Some(tail[..tail.find('"')?].to_owned())
    };
    let inside = in_string_literal(body);
    let mut tracked = vec!["params".to_owned()];
    let mut keys = BTreeSet::new();
    let mut next = 0;
    while next < tracked.len() {
        let name = tracked[next].clone();
        next += 1;
        for (at, _) in body.match_indices(name.as_str()) {
            let (before, rest) = (&body[..at], &body[at + name.len()..]);
            if inside[at] || before.ends_with(is_word) || rest.starts_with(is_word) {
                continue;
            }
            let shown: String = rest.chars().take(40).collect();
            if name == "params" && rest.starts_with(":Value") {
                continue;
            }
            if name != "params" && before.ends_with("let ") && rest.starts_with('=') {
                continue;
            }
            if let Some(key) = before
                .ends_with("(&")
                .then(|| literal(rest, ",\""))
                .flatten()
                .or_else(|| literal(rest, ".get(\""))
            {
                keys.insert(key);
            } else if name == "params" && rest.starts_with(".as_object()") {
                let alias = before
                    .strip_suffix('=')
                    .and_then(|before| before.rsplit_once("let "))
                    .map(|(_, alias)| alias.to_owned())
                    .filter(|alias| !alias.is_empty() && alias.chars().all(is_word))
                    .unwrap_or_else(|| panic!("{verb}: unparsed alias of the request"));
                tracked.push(alias);
            } else if name != "params" && rest.starts_with(".keys()") {
                continue;
            } else {
                panic!("{verb}: unparsed use of the request: {name}{shown}");
            }
        }
    }
    keys
}

/// The argument names a handler that checks its own arguments accepts, read
/// from its `matches!(key.as_str(), ...)` list.
fn own_argument_list(body: &str) -> Option<BTreeSet<String>> {
    let opening = "matches!(key.as_str(),";
    let start = body.find(opening)? + opening.len();
    let end = start + body[start..].find(')')?;
    Some(
        body[start..end]
            .split('|')
            .map(|name| name.trim_matches('"').to_owned())
            .collect(),
    )
}

/// The arguments a tool verb accepts are the ones its declaration lists, and
/// they are the ones its handler reads. For each of the 19 verbs this finds the
/// handler the dispatch match calls and collects every key it reads from the
/// request, then checks that each key read is declared, that each declared key
/// other than `namespace` (resolved by the registry before dispatch) is read,
/// and that each handler which checks its own arguments accepts exactly
/// the declared set.
#[test]
fn every_tool_verb_reads_exactly_its_declared_arguments() {
    assert_eq!(TOOL_HANDLERS.len(), 19);
    for handler in TOOL_HANDLERS.iter() {
        let verb = handler.name;
        let body = handler_body(&dispatched_handler(verb));
        let read = read_keys(verb, &body);
        let declared: BTreeSet<String> = handler
            .params
            .iter()
            .map(|param| param.name.to_owned())
            .collect();
        let undeclared: Vec<&String> = read.difference(&declared).collect();
        assert!(
            undeclared.is_empty(),
            "{verb} reads undeclared {undeclared:?}"
        );
        let unread: Vec<&String> = declared
            .iter()
            .filter(|name| name.as_str() != "namespace" && !read.contains(*name))
            .collect();
        assert!(
            unread.is_empty(),
            "{verb} declares {unread:?} and never reads them"
        );
        let own = own_argument_list(&body);
        assert_eq!(
            own.is_some(),
            matches!(
                verb,
                "tool.unregister" | "tool.correct_source" | "tool.restore"
            ),
            "{verb}: own argument list"
        );
        if let Some(own) = own {
            assert_eq!(own, declared, "{verb} checks its own argument list");
        }
    }
}
