fn format_expressions(mac: &syn::Macro) -> Vec<syn::Expr> {
    use syn::parse::Parser;

    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
        .parse2(mac.tokens.clone())
        .expect("plan error formatting arguments must be inspectable Rust expressions")
        .into_iter()
        .collect()
}

fn adapter_method(source: &str, owner: &str, name: &str) -> syn::ImplItemFn {
    let file = syn::parse_file(source).unwrap();
    let mut methods = Vec::new();
    for item in file.items {
        let syn::Item::Impl(implementation) = item else {
            continue;
        };
        let syn::Type::Path(ty) = *implementation.self_ty else {
            continue;
        };
        if !ty.path.is_ident(owner) {
            continue;
        }
        for item in implementation.items {
            if let syn::ImplItem::Fn(method) = item {
                if method.sig.ident == name {
                    methods.push(method);
                }
            }
        }
    }
    assert_eq!(methods.len(), 1, "expected one {owner}::{name} adapter");
    methods.pop().unwrap()
}

fn named_imports(tree: &syn::UseTree, prefix: &str, output: &mut Vec<(String, String)>) {
    match tree {
        syn::UseTree::Path(path) => {
            named_imports(&path.tree, &format!("{prefix}{}::", path.ident), output)
        }
        syn::UseTree::Group(group) => {
            for entry in &group.items {
                named_imports(entry, prefix, output);
            }
        }
        syn::UseTree::Name(name) => {
            output.push((name.ident.to_string(), format!("{prefix}{}", name.ident)));
        }
        syn::UseTree::Rename(rename) => {
            output.push((
                rename.rename.to_string(),
                format!("{prefix}{}", rename.ident),
            ));
        }
        syn::UseTree::Glob(_) => {
            output.push(("*".into(), format!("{prefix}*")));
        }
    }
}

fn assert_import_origins(source: &str, expected: &[(&str, &str)]) {
    let mut imported = Vec::new();
    for item in syn::parse_file(source).unwrap().items {
        if let syn::Item::Use(import) = item {
            named_imports(&import.tree, "", &mut imported);
        }
    }
    for &(local, path) in expected {
        let origins: Vec<_> = imported
            .iter()
            .filter_map(|(binding, origin)| (binding == local).then_some(origin.as_str()))
            .collect();
        assert_eq!(
            origins,
            [path],
            "unexpected origin for adapter binding {local}"
        );
    }
}

fn assert_adapter_dependencies(method: &syn::ImplItemFn) {
    use std::collections::BTreeSet;
    use syn::visit::Visit;

    struct Calls<'a> {
        allowed_calls: &'a [&'a str],
        allowed_methods: &'a [&'a str],
        allowed_fields: &'a [&'a str],
        calls: BTreeSet<String>,
        methods: BTreeSet<String>,
        order: Vec<String>,
    }

    fn path_name(path: &syn::Path) -> String {
        path.segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>()
            .join("::")
    }

    fn receiver_path(expr: &syn::Expr) -> Option<String> {
        match expr {
            syn::Expr::Path(path) => Some(path_name(&path.path)),
            syn::Expr::Field(field) => {
                let syn::Member::Named(member) = &field.member else {
                    return None;
                };
                Some(format!("{}.{member}", receiver_path(&field.base)?))
            }
            _ => None,
        }
    }

    impl<'ast> Visit<'ast> for Calls<'_> {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            let syn::Expr::Path(function) = call.func.as_ref() else {
                panic!("plan adapters must not invoke dynamic callbacks");
            };
            let name = path_name(&function.path);
            assert!(
                self.allowed_calls.contains(&name.as_str()),
                "unexpected adapter call: {name}"
            );
            self.order.push(name.clone());
            self.calls.insert(name);
            syn::visit::visit_expr_call(self, call);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            let name = call.method.to_string();
            assert!(
                self.allowed_methods.contains(&name.as_str()),
                "unexpected adapter method: {name}"
            );
            if matches!(name.as_str(), "map" | "find" | "any" | "is_some_and") {
                assert!(
                    matches!(call.args.first(), Some(syn::Expr::Closure(_))),
                    "plan adapter callbacks must be inline and inspectable"
                );
            }
            if name == "and_then" {
                assert!(
                    matches!(call.args.first(), Some(syn::Expr::Path(path))
                        if path_name(&path.path) == "Value::as_array_mut"),
                    "plan adapter may only use the static JSON array accessor"
                );
            }
            let expected_receiver = match name.as_str() {
                "validate_plan_envelope" => Some("p"),
                "plan_ops"
                | "plan_bridge_ops"
                | "read_only_refusal"
                | "admits_native_read"
                | "annotate_read_only_refusal" => Some("self"),
                "plan_with_homes" => Some("computer"),
                "place" => Some("self.routing"),
                "place_tool" => Some("computer.routing"),
                "all_verbs_with_names"
                | "mounted_verb_snapshot"
                | "serves_reviewed_native_read" => Some("self.registry"),
                _ => None,
            };
            if let Some(expected) = expected_receiver {
                assert_eq!(
                    receiver_path(&call.receiver).as_deref(),
                    Some(expected),
                    "unexpected receiver for plan adapter method {name}"
                );
            }
            self.order.push(name.clone());
            self.methods.insert(name);
            syn::visit::visit_expr_method_call(self, call);
        }

        fn visit_expr_field(&mut self, field: &'ast syn::ExprField) {
            let syn::Expr::Path(base) = field.base.as_ref() else {
                panic!("plan adapters must not traverse unrelated state");
            };
            let syn::Member::Named(member) = &field.member else {
                panic!("unexpected tuple field in plan adapter");
            };
            let name = format!("{}.{}", path_name(&base.path), member);
            assert!(
                self.allowed_fields.contains(&name.as_str()),
                "unexpected adapter field: {name}"
            );
            syn::visit::visit_expr_field(self, field);
        }

        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            if mac.path.is_ident("format") {
                for expression in format_expressions(mac) {
                    self.visit_expr(&expression);
                }
            } else if mac.path.is_ident("json") {
                assert_eq!(
                    syn::parse2::<syn::LitStr>(mac.tokens.clone())
                        .expect("bridge-control label must be static text")
                        .value(),
                    "bridge-control",
                    "only the static bridge-control JSON label is permitted"
                );
            } else {
                assert!(
                    mac.path.is_ident("cfg")
                        && syn::parse2::<syn::Ident>(mac.tokens.clone())
                            .is_ok_and(|flag| flag == "unix"),
                    "unexpected plan adapter macro: {}",
                    path_name(&mac.path)
                );
            }
        }

        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            let mut imports = Vec::new();
            named_imports(&item.tree, "", &mut imports);
            assert_eq!(
                imports,
                [
                    ("Home".into(), "super::computer_routing::Home".into()),
                    (
                        "Placement".into(),
                        "super::computer_routing::Placement".into()
                    ),
                ],
                "plan adapter local imports are limited to static routing types"
            );
        }

        fn visit_expr_await(&mut self, _: &'ast syn::ExprAwait) {
            panic!("plan adapters must not await execution");
        }

        fn visit_expr_struct(&mut self, _: &'ast syn::ExprStruct) {
            panic!("plan adapters must not construct runtime objects");
        }
    }

    let (calls, methods, fields): (&[&str], &[&str], &[&str]) =
        match method.sig.ident.to_string().as_str() {
            "plan_ops" => (
                &["khive_request::plan_request"],
                // The mounted tool catalog is a second read of the registry
                // (a pinned snapshot, no subprocess call); merging it into the
                // plan catalog adds iterator and JSON accessor methods only.
                &[
                    "all_verbs_with_names",
                    "mounted_verb_snapshot",
                    "into_iter",
                    "map",
                    "chain",
                    "as_str",
                    "unwrap_or_default",
                    "to_owned",
                    "collect",
                    "to_string",
                ],
                &["self.registry", "handler.name"],
            ),
            "plan_response" => (
                &["Some", "Ok", "parse_request"],
                &[
                    "validate_plan_envelope",
                    "ok",
                    "as_ref",
                    "is_some_and",
                    "iter",
                    "any",
                    "plan_bridge_ops",
                    "plan_ops",
                    "plan_with_homes",
                    "read_only_refusal",
                    "annotate_read_only_refusal",
                ],
                &[
                    "p.plan",
                    "p.ops",
                    "self.stdio_bridge",
                    "request.ops",
                    "op.tool",
                    "self.computer",
                    "self.bridge_read_only",
                ],
            ),
            "plan_bridge_ops" => (
                &["serde_json::from_str", "Value::Bool"],
                &["plan_ops", "expect", "get_mut", "and_then", "to_string"],
                &[],
            ),
            // Parses the finished plan and adds the refusal fields; a plan that is
            // not a JSON object becomes an invalid-request error.
            "annotate_read_only_refusal" => (
                &[
                    "serde_json::from_str",
                    "Value::Bool",
                    "Value::String",
                    "Value::Object",
                    "Ok",
                    "Err",
                    "invalid_request_error",
                ],
                &["insert", "into", "to_string"],
                &[],
            ),
            "read_only_refusal" => (
                &[
                    "Some",
                    "khive_runtime::VerbRegistry::read_only_refusal_message",
                ],
                &["is_some", "into", "admits_native_read"],
                &["p.save_to", "parsed.ops", "op.tool", "parsed.mode"],
            ),
            "admits_native_read" => (
                &["Placement::Home"],
                &["place_tool", "serves_reviewed_native_read"],
                &["self.computer", "computer.routing", "self.registry"],
            ),
            "place_tool" => (
                &["Placement::Home"],
                &["split_once", "contains"],
                &["self.routed"],
            ),
            // Reads the local routing table for each stage and writes its
            // `served_by` (or `refused`) field. No connector, no session.
            "plan_with_homes" => (
                &["serde_json::from_str", "parse_request", "Value::from"],
                &[
                    "get_mut",
                    "and_then",
                    "len",
                    "iter_mut",
                    "zip",
                    "place",
                    "to_string",
                ],
                &["parsed.ops", "self.routing"],
            ),
            "validate_plan_envelope" => (
                &["Err", "Ok", "rmcp::ErrorData::invalid_params"],
                &["is_some", "iter", "zip", "find"],
                &[
                    "self.presentation",
                    "self.presentation_per_op",
                    "self.format",
                    "self.format_per_op",
                    "self.save_to",
                    "self.request_id",
                ],
            ),
            name => panic!("unexpected plan adapter: {name}"),
        };
    let mut guard = Calls {
        allowed_calls: calls,
        allowed_methods: methods,
        allowed_fields: fields,
        calls: BTreeSet::new(),
        methods: BTreeSet::new(),
        order: Vec::new(),
    };
    guard.visit_block(&method.block);
    assert_eq!(
        guard.calls,
        calls.iter().map(|name| (*name).to_owned()).collect()
    );
    assert_eq!(
        guard.methods,
        methods.iter().map(|name| (*name).to_owned()).collect()
    );
    let before: &[(&str, &str)] = match method.sig.ident.to_string().as_str() {
        "plan_ops" => &[("all_verbs_with_names", "khive_request::plan_request")],
        "plan_response" => &[
            ("validate_plan_envelope", "parse_request"),
            ("parse_request", "plan_bridge_ops"),
            ("parse_request", "plan_ops"),
            ("plan_ops", "read_only_refusal"),
        ],
        "admits_native_read" => &[("place_tool", "serves_reviewed_native_read")],
        _ => &[],
    };
    for &(first, second) in before {
        assert!(
            guard.order.iter().position(|name| name == first).unwrap()
                < guard.order.iter().position(|name| name == second).unwrap(),
            "{first} must precede {second}"
        );
    }
}

#[test]
fn mcp_plan_adapters_only_validate_presence_read_catalog_and_plan() {
    let server = include_str!("../src/server/bridge.rs");
    assert_import_origins(
        server,
        &[
            ("parse_request", "khive_request::parse_request"),
            ("Value", "serde_json::Value"),
            ("json", "serde_json::json"),
        ],
    );
    for name in [
        "plan_ops",
        "plan_response",
        "plan_bridge_ops",
        "read_only_refusal",
        "admits_native_read",
        "annotate_read_only_refusal",
    ] {
        assert_adapter_dependencies(&adapter_method(server, "KhiveMcpServer", name));
    }
    let request = include_str!("../src/tools/request.rs");
    assert_adapter_dependencies(&adapter_method(
        request,
        "RequestParams",
        "validate_plan_envelope",
    ));
    let computer = include_str!("../src/server/computer_bridge.rs");
    assert_adapter_dependencies(&adapter_method(
        computer,
        "ComputerBridge",
        "plan_with_homes",
    ));
    let routing = include_str!("../src/server/computer_routing.rs");
    assert_adapter_dependencies(&adapter_method(routing, "ComputerRouting", "place_tool"));
}

#[test]
fn mcp_plan_adapter_guards_reject_effect_calls() {
    for (source, owner, name) in [
        (
            include_str!("../src/server/bridge.rs"),
            "KhiveMcpServer",
            "plan_ops",
        ),
        (
            include_str!("../src/server/bridge.rs"),
            "KhiveMcpServer",
            "plan_response",
        ),
        (
            include_str!("../src/tools/request.rs"),
            "RequestParams",
            "validate_plan_envelope",
        ),
        (
            include_str!("../src/server/computer_bridge.rs"),
            "ComputerBridge",
            "plan_with_homes",
        ),
    ] {
        let mut method = adapter_method(source, owner, name);
        method
            .block
            .stmts
            .insert(0, syn::parse_quote!(crate::gate::admit();));
        assert!(
            std::panic::catch_unwind(|| assert_adapter_dependencies(&method)).is_err(),
            "{owner}::{name} accepted the mutation"
        );
    }
}

#[test]
fn the_computer_plan_adapter_guard_rejects_a_send_or_a_session() {
    let source = include_str!("../src/server/computer_bridge.rs");
    let mutations: [syn::Stmt; 3] = [
        syn::parse_quote!(let _ = self.client.send(ops.to_owned(), &options);),
        syn::parse_quote!(let _ = self.routing.connect(transport);),
        syn::parse_quote!(let _ = session.connection.service.call_tool(params);),
    ];
    for (index, mutation) in mutations.into_iter().enumerate() {
        let mut method = adapter_method(source, "ComputerBridge", "plan_with_homes");
        method.block.stmts.insert(0, mutation);
        assert!(
            std::panic::catch_unwind(|| assert_adapter_dependencies(&method)).is_err(),
            "plan_with_homes accepted mutation {index}"
        );
    }
}

#[test]
fn read_only_bridge_plan_guard_rejects_unrelated_or_disguised_calls() {
    let source = include_str!("../src/server/bridge.rs");
    // These expressions are parsed as syntax only. They never run.
    let cases: [(&str, syn::Stmt); 8] = [
        (
            "plan_response",
            syn::parse_quote!(
                use fixture_auxiliary::parse_request;
            ),
        ),
        (
            "plan_response",
            syn::parse_quote!(fixture_auxiliary::observe();),
        ),
        ("read_only_refusal", syn::parse_quote!(fixture.observe();)),
        (
            "admits_native_read",
            syn::parse_quote!(fixture_registry.serves_reviewed_native_read(verb);),
        ),
        (
            "plan_bridge_ops",
            syn::parse_quote!(plan.get_mut("unused").and_then(fixture_auxiliary::observe);),
        ),
        (
            "plan_bridge_ops",
            syn::parse_quote!(json!(fixture_auxiliary::observe());),
        ),
        (
            "annotate_read_only_refusal",
            syn::parse_quote!(fixture_auxiliary::observe();),
        ),
        (
            "annotate_read_only_refusal",
            syn::parse_quote!(let _ = Err(invalid_request_error(reason)).map(Some);),
        ),
    ];
    let parser = [("parse_request", "khive_request::parse_request")];
    assert_import_origins("use khive_request::parse_request;", &parser);
    assert!(std::panic::catch_unwind(|| {
        assert_import_origins("use fixture_auxiliary::parse_request;", &parser)
    })
    .is_err());
    for (index, (name, statement)) in cases.into_iter().enumerate() {
        let mut adapter = adapter_method(source, "KhiveMcpServer", name);
        assert_adapter_dependencies(&adapter);
        adapter.block.stmts.insert(0, statement);
        assert!(
            std::panic::catch_unwind(|| assert_adapter_dependencies(&adapter)).is_err(),
            "{name} accepted unexpected dependency in synthetic case {index}"
        );
    }
}
