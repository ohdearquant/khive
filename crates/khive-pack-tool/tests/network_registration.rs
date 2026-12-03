//! ADR-181 Amendments 13 and 14: registering and pinning a networked row.

use khive_pack_kg::KgPack;
use khive_pack_tool::{RegistryPin, ToolPack};
use khive_runtime::{KhiveRuntime, Namespace, VerbRegistry, VerbRegistryBuilder};
use khive_storage::{Entity, SqlStatement, SqlValue};
use serde_json::{json, Value};

/// The canonical pin bytes and digest of an `exec:` row without `network`,
/// computed before `network` and `executable_digest` joined the pin.
const GOLDEN_BYTES: &str =
    r#"{"schema":null,"side_effect":"write","source":"exec:/bin/sh","trust":"first_party"}"#;
const GOLDEN_DIGEST: &str = "9eb49d5f01dd5bd6bda46a3abd4a5f741aeba70aef1730b1532b5b22aa6f2e35";

const DIGEST_A: &str = "3f7a9c2e5b8d1f4a6c0e9b2d7f5a3c1e8b6d4f2a0c9e7b5d3f1a8c6e4b2d0f9a";
const DIGEST_B: &str = "c4e2a0f8d6b4c2e0a8f6d4b2c0e8a6f4d2b0c8e6a4f2d0b8c6e4a2f0d8b6c4e2";

struct Fixture {
    rt: KhiveRuntime,
    registry: VerbRegistry,
}

impl Fixture {
    fn new() -> Self {
        let rt = KhiveRuntime::memory().expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        Self { rt, registry }
    }

    async fn try_call(&self, verb: &str, args: Value) -> Result<Value, String> {
        self.registry
            .dispatch(verb, args)
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.try_call(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn register(&self, args: Value) -> Result<Value, String> {
        self.try_call("tool.register", args).await
    }

    async fn grant(&self, name: &str) -> Value {
        let request = self
            .call(
                "tool.request",
                json!({"tool":name, "actor":"agent:requester"}),
            )
            .await;
        self.call("tool.grant", json!({"id":request["request_id"]}))
            .await["grant"]
            .clone()
    }

    async fn check(&self, name: &str) -> Value {
        self.call(
            "tool.check",
            json!({"tool":name, "actor":"agent:requester"}),
        )
        .await
    }

    async fn entity(&self, tool: &Value) -> Entity {
        let token = self.rt.authorize(Namespace::local()).unwrap();
        self.rt
            .get_entity(&token, tool["full_id"].as_str().unwrap().parse().unwrap())
            .await
            .unwrap()
    }

    async fn registered(&self, name: &str) -> usize {
        self.call("tool.list", json!({})).await["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| {
                tool["name"]
                    .as_str()
                    .is_some_and(|stored| stored.eq_ignore_ascii_case(name))
            })
            .count()
    }

    /// Writes a row's properties through storage, as the owning pack would.
    async fn properties(&self, tool: &Value, properties: Value) {
        self.rt
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement {
                sql: "UPDATE entities SET version = version + 1, properties = ?1 WHERE id = ?2"
                    .into(),
                params: vec![
                    SqlValue::Json(properties),
                    SqlValue::Text(tool["full_id"].as_str().unwrap().into()),
                ],
                label: None,
            })
            .await
            .unwrap();
    }
}

fn shell(name: &str) -> Value {
    json!({"name":name, "source":"exec:/bin/sh", "side_effect":"write", "trust":"first_party"})
}

/// The BLAKE3 digest of the registered file, computed here independently of
/// the code under test.
fn shell_digest() -> String {
    blake3::hash(&std::fs::read("/bin/sh").expect("read /bin/sh"))
        .to_hex()
        .to_string()
}

fn networked(name: &str, digest: &str) -> Value {
    let mut args = shell(name);
    args["network"] = json!("outbound");
    args["executable_digest"] = json!(digest);
    args
}

#[tokio::test]
async fn a_row_without_network_keeps_its_pin_and_its_grants() {
    let f = Fixture::new();
    let tool = f.register(shell("golden")).await.unwrap()["tool"].clone();
    let pin = RegistryPin::from_entity(&f.entity(&tool).await).unwrap();
    assert_eq!(
        std::str::from_utf8(pin.canonical_bytes()).unwrap(),
        GOLDEN_BYTES
    );
    assert_eq!(pin.definition_digest(), GOLDEN_DIGEST);
    // A grant whose digest was computed before the change still binds.
    let grant = f.grant("golden").await;
    assert_eq!(grant["definition_digest"], GOLDEN_DIGEST);
    let check = f.check("golden").await;
    assert_eq!(check["decision"], "allow");
    assert_eq!(check["source"], "grant");
}

#[tokio::test]
async fn a_networked_row_pins_both_declarations() {
    let f = Fixture::new();
    let digest = shell_digest();
    let tool = f.register(networked("pinned", &digest)).await.unwrap()["tool"].clone();
    let pin = RegistryPin::from_entity(&f.entity(&tool).await).unwrap();
    assert_eq!(
        std::str::from_utf8(pin.canonical_bytes()).unwrap(),
        format!(
            r#"{{"executable_digest":"{digest}","network":"outbound","schema":null,"side_effect":"write","source":"exec:/bin/sh","trust":"first_party"}}"#
        )
    );
    assert_ne!(pin.definition_digest(), GOLDEN_DIGEST);
}

#[tokio::test]
async fn a_declaration_written_under_an_active_grant_ends_that_grant() {
    let digest = shell_digest();
    // Both keys in one storage write, as a networked row carries them, and
    // each key alone.
    let cases = [
        (
            "both",
            vec![
                ("network", json!("outbound")),
                ("executable_digest", json!(digest)),
            ],
        ),
        ("network", vec![("network", json!("outbound"))]),
        (
            "executable_digest",
            vec![("executable_digest", json!(digest))],
        ),
    ];
    for (key, writes) in cases {
        let f = Fixture::new();
        let tool = f.register(shell("granted")).await.unwrap()["tool"].clone();
        let old = f.grant("granted").await;
        assert_eq!(f.check("granted").await["source"], "grant");
        let mut properties = f.entity(&tool).await.properties.unwrap();
        for (name, value) in &writes {
            properties[*name] = value.clone();
        }
        f.properties(&tool, properties).await;
        let pinned = RegistryPin::from_entity(&f.entity(&tool).await).unwrap();
        let pinned = std::str::from_utf8(pinned.canonical_bytes())
            .unwrap()
            .to_string();
        for (name, value) in &writes {
            assert!(
                pinned.contains(&format!("\"{name}\":{value}")),
                "{key}: {pinned}"
            );
        }
        let check = f.check("granted").await;
        assert_eq!(check["source"], "default", "{key}: {check}");
        assert_eq!(check["decision"], "ask", "{key}: {check}");
        let new = f.grant("granted").await;
        assert_ne!(new["definition_digest"], old["definition_digest"], "{key}");
        let pin = RegistryPin::from_entity(&f.entity(&tool).await).unwrap();
        assert_eq!(new["definition_digest"], pin.definition_digest(), "{key}");
        let check = f.check("granted").await;
        assert_eq!(check["decision"], "allow", "{key}: {check}");
        assert_eq!(check["source"], "grant", "{key}: {check}");
        assert_eq!(check["grant_id"], new["id"], "{key}: {check}");
    }
}

#[tokio::test]
async fn register_accepts_outbound_on_an_exec_source_and_refuses_every_other_network() {
    let f = Fixture::new();
    let digest = shell_digest();
    let accepted = f.register(networked("accepted", &digest)).await.unwrap();
    assert_eq!(accepted["created"], true);
    assert_eq!(accepted["tool"]["network"], "outbound");
    assert_eq!(accepted["tool"]["executable_digest"], digest.as_str());
    let stored = f.entity(&accepted["tool"]).await.properties.unwrap();
    assert_eq!(stored["network"], "outbound");
    assert_eq!(stored["executable_digest"], digest.as_str());
    let plain = f.register(shell("plain")).await.unwrap();
    assert!(plain["tool"]["network"].is_null());
    assert!(plain["tool"]["executable_digest"].is_null());

    for (index, network) in [
        json!(null),
        json!("inbound"),
        json!("OUTBOUND"),
        json!(true),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("refused-{index}");
        let mut args = networked(&name, DIGEST_A);
        args["network"] = network.clone();
        let error = f.register(args).await.unwrap_err();
        assert!(
            error.contains("network must be \"outbound\""),
            "{network}: {error}"
        );
        assert!(error.contains(&network.to_string()), "{network}: {error}");
        assert_eq!(f.registered(&name).await, 0, "{network}");
    }

    let mut mcp = networked("mcp-networked", DIGEST_A);
    mcp["source"] = json!("mcp:server");
    let error = f.register(mcp).await.unwrap_err();
    assert!(
        error.contains("accepted only on an exec: source"),
        "{error}"
    );
    assert!(error.contains("mcp:server"), "{error}");
    assert_eq!(f.registered("mcp-networked").await, 0);

    let mut sourceless = networked("sourceless", DIGEST_A);
    sourceless.as_object_mut().unwrap().remove("source");
    let error = f.register(sourceless).await.unwrap_err();
    assert!(error.contains("has no source"), "{error}");
    assert_eq!(f.registered("sourceless").await, 0);
}

#[tokio::test]
async fn register_refuses_either_declaration_alone_and_a_malformed_digest() {
    let f = Fixture::new();
    assert_eq!(
        f.register(networked("control", &shell_digest()))
            .await
            .unwrap()["created"],
        true
    );

    let mut alone = shell("network-alone");
    alone["network"] = json!("outbound");
    let error = f.register(alone).await.unwrap_err();
    assert!(
        error.contains("network requires executable_digest"),
        "{error}"
    );

    let mut alone = shell("digest-alone");
    alone["executable_digest"] = json!(DIGEST_A);
    let error = f.register(alone).await.unwrap_err();
    assert!(
        error.contains("executable_digest is accepted only with network"),
        "{error}"
    );

    let mut long = DIGEST_A.to_string();
    long.push('0');
    for (digest, reason) in [
        (
            json!(DIGEST_A.to_uppercase()),
            "a character outside 0-9 and a-f".to_string(),
        ),
        (json!(&DIGEST_A[..63]), "got 63 characters".to_string()),
        (json!(long), "got 65 characters".to_string()),
        (
            json!("g".repeat(64)),
            "a character outside 0-9 and a-f".to_string(),
        ),
        (json!(7), "got a number".to_string()),
    ] {
        let args = networked("malformed", "");
        let mut args = args;
        args["executable_digest"] = digest.clone();
        let error = f.register(args).await.unwrap_err();
        assert!(
            error.contains("executable_digest must be") && error.contains(&reason),
            "{digest}: {error}"
        );
    }
    for name in ["network-alone", "digest-alone", "malformed"] {
        assert_eq!(f.registered(name).await, 0, "{name}");
    }
}

#[tokio::test]
async fn a_registration_on_an_existing_name_cannot_change_or_add_a_declaration() {
    let f = Fixture::new();
    let first = f.register(networked("held", DIGEST_A)).await.unwrap();
    let id = first["tool"]["full_id"].clone();
    let before = f.entity(&first["tool"]).await;

    let error = f.register(networked("held", DIGEST_B)).await.unwrap_err();
    assert!(error.contains("executable_digest differs"), "{error}");
    assert!(error.contains(DIGEST_A), "{error}");

    for args in [networked("HELD", DIGEST_A), shell("held")] {
        let same = f.register(args.clone()).await.unwrap();
        assert_eq!(same["created"], false, "{args}");
        assert_eq!(same["updated"], false, "{args}");
        assert_eq!(same["unchanged"], true, "{args}");
        assert_eq!(same["tool"]["full_id"], id, "{args}");
    }
    let after = f.entity(&first["tool"]).await;
    assert_eq!(after.version, before.version);
    assert_eq!(after.properties, before.properties);

    f.register(shell("bare")).await.unwrap();
    let error = f.register(networked("bare", DIGEST_A)).await.unwrap_err();
    assert!(error.contains("network differs"), "{error}");
    assert!(error.contains("which has no network"), "{error}");
    let error = f
        .try_call(
            "tool.register",
            json!({"name":"bare", "network":"outbound", "executable_digest":DIGEST_A}),
        )
        .await
        .unwrap_err();
    assert!(error.contains("network differs"), "{error}");
}
