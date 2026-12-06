use std::error::Error;
use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::engine_config::{GitWriteSectionConfig, KhiveConfig};

fn rule() -> Value {
    json!({"id":"fixture_rule", "fields":["title", "body"], "contains":"Synthetic Marker"})
}

fn document(rules: Value) -> String {
    let value = toml::Value::try_from(json!({"git_write":{"public_write_rules":rules}})).unwrap();
    toml::to_string(&value).unwrap()
}

fn load(path: &Path, raw: &str) -> Result<KhiveConfig, ConfigError> {
    std::fs::write(path, raw).unwrap();
    KhiveConfig::load(Some(path)).map(|value| value.expect("fixture file exists"))
}

fn assert_no_literal(error: &ConfigError, marker: &str) {
    let mut cause: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(error) = cause {
        assert!(
            !error.to_string().contains(marker),
            "Display retained fixture text"
        );
        assert!(
            !format!("{error:?}").contains(marker),
            "Debug retained fixture text"
        );
        cause = error.source();
    }
}

#[test]
fn absent_and_empty_rules_keep_exact_legacy_identity_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("selected.toml");
    let expected = concat!(
        "{\"program\":null,\"allowed\":[],\"actors\":{},\"repositories\":{},",
        "\"credential_resolver\":[\"/usr/bin/security\",\"find-generic-password\",",
        "\"-w\",\"-s\",\"{ref}\"],\"contract_faults\":false,\"fault\":null}"
    );
    for raw in ["".to_owned(), document(json!([]))] {
        let config = load(&path, &raw).unwrap();
        assert!(config.git_write.public_write_rules.is_empty());
        assert_eq!(serde_json::to_string(&config.git_write).unwrap(), expected);
        assert!(KhiveConfig::load_discovered(&path).unwrap().is_some());
    }
    let absent_flag = load(&path, &document(json!([rule()]))).unwrap();
    let mut explicit = rule();
    explicit["ascii_case_insensitive"] = json!(false);
    let explicit_flag = load(&path, &document(json!([explicit]))).unwrap();
    assert_eq!(
        serde_json::to_vec(&absent_flag.git_write).unwrap(),
        serde_json::to_vec(&explicit_flag.git_write).unwrap()
    );
}

#[test]
fn exact_rule_bounds_preserve_order_bytes_and_runtime_conversion() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("selected.toml");
    let rules: Vec<_> = (0..64)
        .map(|index| {
            json!({
                "id":format!("r{index:02}{}", "_".repeat(61)),
                "fields":["body", "title"],
                "contains":"é".repeat(512),
                "ascii_case_insensitive":index % 2 == 0,
            })
        })
        .collect();
    let config = load(&path, &document(json!(rules))).unwrap();
    assert_eq!(config.git_write.public_write_rules.len(), 64);
    for (index, rule) in config.git_write.public_write_rules.iter().enumerate() {
        assert_eq!(rule.id, format!("r{index:02}{}", "_".repeat(61)));
        assert_eq!(
            rule.fields,
            [GitPublicWriteField::Body, GitPublicWriteField::Title]
        );
        assert_eq!(rule.contains, "é".repeat(512));
        assert_eq!(rule.ascii_case_insensitive, index % 2 == 0);
    }
    assert!(!format!("{:?}", config.git_write).contains("éé"));
    let converted =
        crate::config::runtime_config_from_khive_config(&config, crate::RuntimeConfig::default());
    assert_eq!(
        converted.git_write.public_write_rules,
        config.git_write.public_write_rules
    );
}

#[test]
fn real_loader_rejects_closed_field_type_and_limit_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("selected.toml");
    let mut invalid = vec![json!(false), json!([false]), json!(vec![rule(); 65])];
    for field in ["id", "fields", "contains"] {
        let mut missing = rule();
        missing.as_object_mut().unwrap().remove(field);
        invalid.push(json!([missing]));
    }
    for (field, value) in [
        ("id", json!("")),
        ("id", json!("Upper")),
        ("id", json!("0first")),
        ("id", json!("with-hyphen")),
        ("id", json!("é")),
        ("id", json!("a".repeat(65))),
        ("id", json!(12)),
        ("fields", json!([])),
        ("fields", json!(["title", "title"])),
        ("fields", json!(["title", "body", "title"])),
        ("fields", json!(["fixture_other"])),
        ("fields", json!("title")),
        ("contains", json!("")),
        ("contains", json!("x\0y")),
        ("contains", json!("é".repeat(513))),
        ("contains", json!("x".repeat(1025))),
        ("contains", json!(false)),
        ("ascii_case_insensitive", json!("true")),
        ("ascii_case_insensitive", json!(1)),
        ("fixture_unknown", json!("Synthetic Marker")),
    ] {
        let mut changed = rule();
        changed[field] = value;
        invalid.push(json!([changed]));
    }
    invalid.push(json!([rule(), rule()]));
    for (index, rules) in invalid.into_iter().enumerate() {
        let error = load(&path, &document(rules)).expect_err("invalid policy must refuse");
        assert!(
            error.to_string().contains("public_write_rules"),
            "case {index}"
        );
        assert_no_literal(&error, "Synthetic Marker");
    }
    // Programmatic hosts reach the same validation even with no configured engines.
    let mut config = KhiveConfig::default();
    config.git_write.public_write_rules = vec![GitPublicWriteRule {
        id: "fixture_rule".to_owned(),
        fields: vec![],
        contains: "Synthetic Marker".to_owned(),
        ascii_case_insensitive: false,
    }];
    assert!(config.engines.is_empty());
    assert!(config.validate().is_err());
    assert!(config.git_write.validate_dev_loop().is_err());
}

#[test]
fn parser_failures_drop_literal_bearing_input_and_error_causes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("selected.toml");
    let valid = document(json!([rule()]));
    let malformed = [
        "[[git_write.public_write_rules]]\ncontains = \"Synthetic Marker\n".to_owned(),
        "[[git_write.public_write_rules]]\ncontains = \"Synthetic Marker\"\ncontains = \"again\"\n"
            .to_owned(),
        format!("{valid}\n[schema]\nstrict = \"wrong type\"\n"),
        format!("{valid}\n[embed]\nbatch_size = \"wrong type\"\n"),
        format!("{valid}\n[actor]\nrequire_attributed = \"wrong type\"\n"),
    ];
    for raw in malformed {
        let error = load(&path, &raw).unwrap_err();
        assert_no_literal(&error, "Synthetic Marker");
        assert!(error
            .to_string()
            .contains(path.canonicalize().unwrap().to_str().unwrap()));
    }
    let error = load(&path, "# fixture\n[invalid header\n").unwrap_err();
    assert!(matches!(&error, ConfigError::Parse { .. }));
    assert!(error.to_string().contains("line 2"));
    assert!(error.to_string().contains("column"));
    assert!(error.to_string().contains("invalid table header"));
}

#[test]
fn every_discovery_tier_refuses_nonempty_rules_but_host_selection_accepts() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    let home = tmp.path().join("home");
    let database = tmp.path().join("database");
    let db = database.join(".khive/fixture.db");
    let candidates = [
        project.join("khive.toml"),
        database.join(".khive/config.toml"),
        home.join(".khive/config.toml"),
    ];
    std::fs::create_dir_all(&project).unwrap();
    for selected in &candidates {
        std::fs::create_dir_all(selected.parent().unwrap()).unwrap();
        std::fs::write(selected, document(json!([rule()]))).unwrap();
        let error = KhiveConfig::load_with_roots(&project, Some(&home), Some(&db)).unwrap_err();
        assert!(error.to_string().contains("explicitly host-selected"));
        assert_no_literal(&error, "Synthetic Marker");
        let explicit = KhiveConfig::load_with_home_fallback_and_source(Some(selected), Some(&db))
            .unwrap()
            .unwrap();
        assert_eq!(explicit.0.git_write.public_write_rules.len(), 1);
        assert_eq!(explicit.1, selected.canonicalize().unwrap());
        assert!(KhiveConfig::load_discovered_with_source(selected).is_err());
        assert!(
            KhiveConfig::require_attributed_in_tiers(&project, Some(&home), Some(&db)).is_err()
        );
        std::fs::write(selected, document(json!([]))).unwrap();
        let discovered = KhiveConfig::load_discovered_with_source(selected)
            .unwrap()
            .unwrap();
        assert!(discovered.0.git_write.public_write_rules.is_empty());
        assert_eq!(discovered.1, selected.canonicalize().unwrap());
        std::fs::remove_file(selected).unwrap();
    }
    let missing = project.join("missing.toml");
    assert!(matches!(
        KhiveConfig::load_discovered_with_source(&missing),
        Err(ConfigError::ExplicitConfigMissing { .. })
    ));
    assert!(
        KhiveConfig::load_with_roots(&project, Some(&home), Some(&db))
            .unwrap()
            .is_none()
    );
}

#[test]
fn discovered_zero_policy_cannot_replace_explicit_host_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let selected = tmp.path().join("host.toml");
    let discovered = tmp.path().join("khive.toml");
    std::fs::write(&selected, document(json!([rule()]))).unwrap();
    std::fs::write(&discovered, document(json!([]))).unwrap();
    let config = KhiveConfig::load_with_home_fallback_and_source(Some(&selected), None)
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(config.git_write.public_write_rules.len(), 1);
    assert_eq!(
        config.git_write.public_write_rules[0].contains,
        "Synthetic Marker"
    );
    assert_eq!(GitWriteSectionConfig::default().public_write_rules.len(), 0);
}
