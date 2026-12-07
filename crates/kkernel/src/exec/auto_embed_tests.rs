use super::*;
use clap::Parser;
use std::cell::RefCell;

fn selected(path: &std::path::Path, automatic: bool) {
    std::fs::write(
        path,
        format!(
            "[runtime]\npacks=['kg']\n[embed]\nauto_embed={automatic}\n\
             [[engines]]\nname='unregistered-peer'\n"
        ),
    )
    .unwrap();
}

fn args(path: &std::path::Path) -> ExecArgs {
    ExecArgs::parse_from([
        "exec",
        "whoami()",
        "--db",
        ":memory:",
        "--config",
        path.to_str().unwrap(),
        "--actor",
        "lambda:automatic-fixture",
    ])
}

#[test]
fn exec_serving_policy_preserves_actor_and_explicit_maintenance_engines() {
    if crate::test_process::run_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    for automatic in [false, true] {
        selected(&path, automatic);
        let (actual, anchor) = resolve_exec_runtime_config(&args(&path)).unwrap();
        assert!(anchor.is_none());
        assert_eq!(actual.configured_engines().is_empty(), !automatic);
        assert_eq!(actual.actor_id.as_deref(), Some("lambda:automatic-fixture"));
        let maintenance = khive_mcp::serve::resolve_runtime_config(RuntimeConfigInputs {
            db: Some(":memory:"),
            config: Some(&path),
            namespace: Namespace::local(),
            namespace_explicit: true,
            actor_explicit: false,
            no_embed: false,
            packs: None,
            brain_profile: None,
        })
        .unwrap();
        assert_eq!(maintenance.configured_engines().len(), 1);
        assert_eq!(
            maintenance.configured_engines()[0].name,
            "unregistered-peer"
        );
    }
}

thread_local! {
    static FORWARDED: RefCell<Option<(String, Option<khive_mcp::daemon::DaemonConfigSelection>)>> = const { RefCell::new(None) };
}

fn forwarded<'a>(
    frame: &'a DaemonRequestFrame,
    config: Option<khive_mcp::daemon::DaemonConfigSelection>,
    _: Option<&'a str>,
    _: Vec<String>,
) -> super::super::refusal::ForwardFuture<'a> {
    FORWARDED.with(|capture| *capture.borrow_mut() = Some((frame.config_id.clone(), config)));
    Box::pin(async {
        Some(Ok(
            r#"{"results":[{"ok":true,"tool":"whoami","result":{}}],"summary":{"total":1,"succeeded":1,"failed":0}}"#.into(),
        ))
    })
}

fn no_daemon<'a>(
    _: &'a DaemonRequestFrame,
    _: Option<khive_mcp::daemon::DaemonConfigSelection>,
    _: Option<&'a str>,
    _: Vec<String>,
) -> super::super::refusal::ForwardFuture<'a> {
    Box::pin(async { None })
}

#[tokio::test(flavor = "current_thread")]
async fn actual_exec_forward_and_fallback_share_the_serving_policy() {
    if crate::test_process::run_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    selected(&path, false);
    let (config, anchor) = resolve_exec_runtime_config(&args(&path)).unwrap();
    let declared = khive_runtime::KhiveConfig::load(Some(&path))
        .unwrap()
        .unwrap();
    let daemon = khive_mcp::serve::resolve_serving_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::local(),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    })
    .unwrap();
    let expected = compute_config_id(&daemon, Some(&declared));
    let context = || ExecDbContext {
        raw: Some(":memory:".into()),
        anchor: anchor.clone(),
        config: Some(path.clone()),
    };
    run_exec_inline_with_forward(
        "whoami()".into(),
        config.clone(),
        None,
        None,
        None,
        context(),
        true,
        forwarded,
    )
    .await
    .unwrap();
    assert_eq!(
        FORWARDED.with(|capture| capture.borrow_mut().take()),
        Some((
            expected,
            Some(khive_mcp::daemon::DaemonConfigSelection::Explicit(
                path.clone()
            ))
        ))
    );

    // This is the real local construction and dispatch path, not a successful
    // mock reply. A stale resolver tries to build the unknown provider first.
    run_exec_inline_with_forward(
        r#"create(kind="observation", content="automatic fallback fixture")"#.into(),
        config,
        None,
        None,
        None,
        context(),
        true,
        no_daemon,
    )
    .await
    .unwrap();
    selected(&path, true);
    let (enabled, _) = resolve_exec_runtime_config(&args(&path)).unwrap();
    let error = run_exec_inline_with_forward(
        "whoami()".into(),
        enabled,
        None,
        None,
        None,
        context(),
        true,
        no_daemon,
    )
    .await
    .expect_err("enabled fallback must still construct its configured provider");
    assert!(
        format!("{error:#}").contains("unregistered-peer"),
        "{error:#}"
    );
}
