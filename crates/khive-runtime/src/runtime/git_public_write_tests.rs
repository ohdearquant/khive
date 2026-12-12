use super::*;
use crate::engine_config::{GitPublicWriteField, GitPublicWriteRule};

fn policy_config(valid: bool) -> RuntimeConfig {
    let mut config = RuntimeConfig {
        db_path: None,
        ..RuntimeConfig::no_embeddings()
    };
    config.git_write.public_write_rules = vec![GitPublicWriteRule {
        id: "fixture_rule".to_owned(),
        fields: if valid {
            vec![GitPublicWriteField::Title]
        } else {
            vec![]
        },
        contains: "Synthetic Marker".to_owned(),
        ascii_case_insensitive: false,
    }];
    config
}

fn refused(result: RuntimeResult<KhiveRuntime>) {
    let Err(error) = result else {
        panic!("invalid public-write policy was admitted")
    };
    assert!(matches!(&error, RuntimeError::InvalidInput(_)));
    assert!(error.to_string().contains("public_write_rules[0].fields"));
    assert!(!format!("{error:?}").contains("Synthetic Marker"));
}

fn opened() -> Arc<StorageBackend> {
    let backend = StorageBackend::memory().unwrap();
    backend.prepare_core_schema().unwrap();
    Arc::new(backend)
}

#[test]
#[serial_test::serial(config_ledger)]
fn invalid_public_policy_refuses_before_either_file_open() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("not-created");
    let mut config = policy_config(false);
    config.db_path = Some(parent.join("fixture.db"));
    refused(KhiveRuntime::new_with_file_backend(
        config.clone(),
        true,
        |_| panic!("invalid policy reached writable backend open"),
    ));
    refused(KhiveRuntime::new_readonly_with_file_backend(config, |_| {
        panic!("invalid policy reached read-only backend open")
    }));
    assert!(!parent.exists());
}

#[test]
#[serial_test::serial(config_ledger)]
fn every_programmatic_construction_path_rejects_invalid_public_policy() {
    let config = policy_config(false);
    let backend = opened();
    refused(KhiveRuntime::new(config.clone()));
    refused(KhiveRuntime::new_readonly(config.clone()));
    refused(KhiveRuntime::try_from_backend(
        backend.clone(),
        config.clone(),
    ));
    refused(KhiveRuntime::from_prepared_backend(
        backend.clone(),
        config.clone(),
    ));
    let root = crate::resource_admission::BackgroundRoot::start(
        KhiveRuntime::validated_background_limits(&config).unwrap(),
        crate::resource_admission::CleanupPolicy::new(crate::daemon::drain_timeout()),
    )
    .unwrap();
    refused(KhiveRuntime::try_from_backend_in_domain(
        backend, config, root,
    ));
}

#[test]
#[serial_test::serial(config_ledger)]
fn construction_accepts_valid_and_empty_rules_without_revalidating_other_git_policy() {
    for valid_rules in [false, true] {
        let mut config = policy_config(true);
        if !valid_rules {
            config.git_write.public_write_rules.clear();
        }
        // This unrelated existing handler-level refusal must not become a new
        // runtime-startup requirement as a side effect of A41 rule validation.
        config.git_write.credential_resolver.clear();
        assert!(config.git_write.validate_dev_loop().is_err());
        let backend = opened();
        let check = |result: RuntimeResult<KhiveRuntime>| {
            let runtime = result.expect("valid public policy");
            assert_eq!(
                runtime.config.git_write.public_write_rules,
                config.git_write.public_write_rules
            );
        };
        check(KhiveRuntime::new(config.clone()));
        check(KhiveRuntime::new_readonly(config.clone()));
        check(KhiveRuntime::try_from_backend(
            backend.clone(),
            config.clone(),
        ));
        check(KhiveRuntime::from_prepared_backend(
            backend.clone(),
            config.clone(),
        ));
        let root = crate::resource_admission::BackgroundRoot::start(
            KhiveRuntime::validated_background_limits(&config).unwrap(),
            crate::resource_admission::CleanupPolicy::new(crate::daemon::drain_timeout()),
        )
        .unwrap();
        assert!(KhiveRuntime::try_from_backend_in_domain(backend, config, root).is_ok());
    }
}
