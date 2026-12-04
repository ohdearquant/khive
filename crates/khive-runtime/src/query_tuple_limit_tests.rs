use std::ffi::OsStr;
use std::sync::Arc;
use std::time::Duration;

use khive_db::StorageBackend;
use khive_query::CompileOptions;
use khive_storage::EdgeRelation;
use tokio::sync::Notify;

use super::{parse_setting, SETTING};
use crate::{KhiveRuntime, Namespace, NamespaceToken, RuntimeConfig, RuntimeError};

tokio::task_local! {
    static PROBE_BARRIER: Arc<ProbeBarrier>;
}

#[derive(Default)]
struct ProbeBarrier {
    admitted: Notify,
    resume: Notify,
}

pub(super) async fn pause_after_probe() {
    if let Ok(barrier) = PROBE_BARRIER.try_with(Arc::clone) {
        barrier.admitted.notify_one();
        barrier.resume.notified().await;
    }
}

#[test]
fn tuple_limit_setting_accepts_only_unsigned_decimal_in_range() {
    assert_eq!(parse_setting(None).unwrap(), Some(8_192));
    for (value, expected) in [
        ("0", None),
        ("  42\t", Some(42)),
        ("9223372036854775806", Some(i64::MAX - 1)),
    ] {
        assert_eq!(parse_setting(Some(OsStr::new(value))).unwrap(), expected);
    }
    for value in [
        "",
        "  ",
        "-1",
        "+1",
        "2.5",
        "١",
        "9223372036854775807",
        "9223372036854775808",
    ] {
        assert!(parse_setting(Some(OsStr::new(value)))
            .unwrap_err()
            .to_string()
            .contains(SETTING));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(parse_setting(Some(OsStr::from_bytes(&[0xff])))
            .unwrap_err()
            .to_string()
            .contains(SETTING));
    }
}

#[tokio::test]
async fn tuple_limit_is_validated_by_all_runtime_constructor_paths() {
    const CHILD: &str = "KHIVE_TUPLE_LIMIT_CONSTRUCTOR_FIXTURE";
    let setting = std::env::var_os(CHILD);
    if setting.is_none() {
        for value in [None, Some("0"), Some("13"), Some("+13")] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "query_tuple_limit::tests::tuple_limit_is_validated_by_all_runtime_constructor_paths"])
                .env(CHILD, value.unwrap_or("absent"));
            if let Some(value) = value {
                child.env(SETTING, value);
            } else {
                child.env_remove(SETTING);
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{value:?}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        return;
    }

    let config = RuntimeConfig {
        db_path: None,
        ..RuntimeConfig::no_embeddings()
    };
    let opened = || {
        let backend = StorageBackend::memory().unwrap();
        backend.prepare_core_schema().unwrap();
        Arc::new(backend)
    };
    let invalid = setting.as_deref() == Some(OsStr::new("+13"));
    let runtime = KhiveRuntime::new(config.clone());
    let readonly = KhiveRuntime::new_readonly(config.clone());
    let prepared = KhiveRuntime::from_prepared_backend(opened(), config.clone());
    let backend = KhiveRuntime::try_from_backend(opened(), config.clone());
    if invalid {
        for result in [runtime, readonly, prepared, backend] {
            let Err(error) = result else {
                panic!("constructor accepted an invalid setting");
            };
            assert!(error.to_string().contains(SETTING), "{error}");
        }
        // A backend already in a host admission domain also validates the
        // value before preparing engines. The domain itself does not read it.
        let root = crate::resource_admission::BackgroundRoot::start(
            KhiveRuntime::validated_background_limits(&config).unwrap(),
            crate::resource_admission::CleanupPolicy::new(crate::daemon::drain_timeout()),
        )
        .unwrap();
        let Err(error) = KhiveRuntime::try_from_backend_in_domain(opened(), config, root) else {
            panic!("in-domain constructor accepted an invalid setting");
        };
        assert!(error.to_string().contains(SETTING), "{error}");
        return;
    }
    let runtime = runtime.unwrap();
    let in_domain = KhiveRuntime::try_from_backend_in_domain(
        opened(),
        config,
        runtime.background_root().unwrap(),
    );
    let expected = match setting.unwrap().to_str().unwrap() {
        "absent" => Some(8_192),
        "0" => None,
        "13" => Some(13),
        value => panic!("unexpected fixture setting {value:?}"),
    };
    for runtime in [Ok(runtime), readonly, prepared, backend, in_domain] {
        assert_eq!(runtime.unwrap().gql_match_tuple_limit, expected);
    }
}

async fn concept(runtime: &KhiveRuntime, token: &NamespaceToken, name: &str) -> uuid::Uuid {
    runtime
        .create_entity_with_embedding_report(token, "concept", None, name, None, None, vec![])
        .await
        .unwrap()
        .0
        .id
}

#[tokio::test]
async fn admitted_tuple_probe_and_page_share_one_read_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: Some(dir.path().join("tuple-snapshot.db")),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    runtime.gql_match_tuple_limit = Some(2);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let root = concept(&runtime, &token, "tuple root").await;
    let anchor = concept(&runtime, &token, "tuple anchor").await;
    runtime
        .link(&token, root, anchor, EdgeRelation::Extends, 1.0, None)
        .await
        .unwrap();
    let old = concept(&runtime, &token, "middle").await;
    let other = concept(&runtime, &token, "zulu").await;
    let new = concept(&runtime, &token, "first").await;
    for leaf in [old, other] {
        runtime
            .link(&token, root, leaf, EdgeRelation::VariantOf, 1.0, None)
            .await
            .unwrap();
    }

    let source = format!(
        "MATCH (a:concept)-[:extends]->(b:concept), (a)-[:variant_of]->(c:concept) \
         WHERE a.id = '{root}' RETURN c.name ORDER BY c.name"
    );
    let opts = || CompileOptions {
        max_limit: 1,
        ..Default::default()
    };
    let barrier = Arc::new(ProbeBarrier::default());
    let task = {
        let runtime = runtime.clone();
        let token = token.clone();
        let source = source.clone();
        let barrier = barrier.clone();
        tokio::spawn(async move {
            PROBE_BARRIER
                .scope(
                    barrier,
                    runtime.query_with_metadata(&token, &source, opts()),
                )
                .await
        })
    };
    let timeout = Duration::from_secs(10);
    tokio::time::timeout(timeout, barrier.admitted.notified())
        .await
        .expect("the probe must admit and hold the snapshot");
    tokio::time::timeout(
        timeout,
        runtime.link(&token, root, new, EdgeRelation::VariantOf, 1.0, None),
    )
    .await
    .expect("WAL writer must commit before the reader resumes")
    .unwrap();
    barrier.resume.notify_one();
    let page = tokio::time::timeout(timeout, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(page.rows[0].text("c_name"), Ok("middle"));
    assert!(page.has_more);
    assert_eq!(page.next_offset, Some(1));
    match runtime.query_with_metadata(&token, &source, opts()).await {
        Err(RuntimeError::Khive(error)) => {
            assert_eq!(
                error
                    .details()
                    .and_then(|details| details.get("observed_at_least")),
                Some("3"),
            );
        }
        result => panic!("expected the next snapshot to refuse, got {result:?}"),
    }

    runtime.gql_match_tuple_limit = None;
    let unlimited = runtime
        .query_with_metadata(&token, &source, opts())
        .await
        .unwrap();
    assert_eq!(unlimited.rows[0].text("c_name"), Ok("first"));
    assert_eq!(unlimited.next_offset, Some(1));
}
