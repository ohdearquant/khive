use super::*;
use async_trait::async_trait;
use khive_runtime::{EmbedderProvider, KhiveRuntime, RuntimeError};
use lattice_embed::{EmbeddingModel, EmbeddingService};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::server::{compute_config_id, KhiveMcpServer};
use crate::tools::request::RequestParams;

const MODEL: &str = "all-minilm-l6-v2";

fn serving(path: &Path, no_embed: bool) -> RuntimeConfig {
    crate::serve::resolve_serving_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(path),
        namespace: Namespace::local(),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed,
        packs: Some(vec!["kg".into()]),
        brain_profile: None,
    })
    .unwrap()
}

fn selected(path: &Path, automatic: Option<bool>, model: &str) {
    let policy = automatic
        .map(|value| format!("[embed]\nauto_embed = {value}\n"))
        .unwrap_or_default();
    std::fs::write(path, format!("{policy}[[engines]]\nname = {model:?}\n")).unwrap();
}

async fn dispatch(server: &KhiveMcpServer, ops: &str) -> Value {
    let raw = server
        .dispatch_request_local(RequestParams {
            ops: ops.into(),
            presentation: Some("verbose".into()),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let reply: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(reply["summary"]["succeeded"], 1, "{reply}");
    reply["results"][0]["result"].clone()
}

#[test]
fn serving_auto_embed_resolves_without_changing_explicit_maintenance_engines() {
    if isolated() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    let mut enabled_identity = None;
    for automatic in [None, Some(true), Some(false)] {
        selected(&path, automatic, MODEL);
        let declared = KhiveConfig::load(Some(&path)).unwrap().unwrap();
        for no_embed in [false, true] {
            let config = serving(&path, no_embed);
            let suppressed = no_embed || automatic == Some(false);
            assert_eq!(config.configured_engines().is_empty(), suppressed);
            let maintenance = resolve(&path, no_embed);
            assert_eq!(maintenance.configured_engines().is_empty(), no_embed);
            let identity = compute_config_id(&config, Some(&declared));
            if no_embed {
                continue;
            }
            if automatic == Some(false) {
                assert_ne!(Some(&identity), enabled_identity.as_ref());
                assert_ne!(identity, compute_config_id(&maintenance, Some(&declared)));
            } else if let Some(prior) = &enabled_identity {
                assert_eq!(&identity, prior, "omitted and explicit true are equivalent");
            } else {
                enabled_identity = Some(identity);
            }
        }
    }
}

#[test]
fn serving_compares_legacy_declarations_before_suppression() {
    if isolated() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    std::fs::write(&path, "[embed]\nauto_embed=false\nmodel='custom-peer'\ndimensions=384\ndevice='cpu'\n[embed.fields]\ninclude=['name']\n[[engines]]\nname='custom-peer'\ndims=384\n").unwrap();
    for no_embed in [false, true] {
        let capture = Capture::default();
        let config =
            tracing::subscriber::with_default(capture.subscriber(), || serving(&path, no_embed));
        assert!(config.configured_engines().is_empty());
        let warnings = capture.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("embed.device"));
        assert!(warnings[0].contains("embed.fields.include"));
        for absent in ["embed.auto_embed", "embed.model", "embed.dimensions"] {
            assert!(!warnings[0].contains(absent), "{warnings:?}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn actual_mcp_boot_applies_auto_false_without_the_no_embed_flag() {
    if isolated() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    selected(&path, Some(false), "unregistered-peer");
    let args = Args::parse_from([
        "mcp",
        "--db",
        ":memory:",
        "--config",
        path.to_str().unwrap(),
        "--pack",
        "kg",
    ]);
    assert!(!args.no_embed);
    let (server, schedule) = build_server(&args).await.unwrap();
    assert!(schedule.is_none());
    let note = dispatch(
        &server,
        r#"create(kind="observation", content="automatic policy fixture")"#,
    )
    .await;
    let read = dispatch(
        &server,
        &format!("get(id={:?})", note["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(read["content"], "automatic policy fixture");
    server.shutdown_audit_batch().await.unwrap();
    drop(server);

    selected(&path, Some(true), "unregistered-peer");
    let error = match build_server(&args).await {
        Ok(_) => panic!("enabled serving must still validate and bind its declared provider"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains("unregistered-peer"),
        "{error:#}"
    );
}

struct CountingProvider(Arc<AtomicUsize>);

#[async_trait]
impl EmbeddingService for CountingProvider {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> lattice_embed::Result<Vec<Vec<f32>>> {
        self.0.fetch_add(texts.len(), Ordering::SeqCst);
        Ok(texts.iter().map(|_| vec![1.0; 384]).collect())
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "automatic-policy-test"
    }
}

#[async_trait]
impl EmbedderProvider for CountingProvider {
    fn name(&self) -> &str {
        MODEL
    }
    fn dimensions(&self) -> usize {
        384
    }
    async fn build(&self) -> Result<Arc<dyn EmbeddingService>, RuntimeError> {
        Ok(Arc::new(Self(self.0.clone())))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn disabled_serving_writes_no_vector_and_retains_custom_provider_behavior() {
    if isolated() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    selected(&path, Some(false), MODEL);
    let declared = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let runtime: KhiveRuntime =
        crate::serve::build_single_backend_runtime(serving(&path, false), &declared)
            .await
            .unwrap();
    assert!(runtime.registered_embedding_model_names().is_empty());
    let vectors = runtime
        .backend()
        .vectors_for_namespace("all_minilm_l6_v2", MODEL, 384, "local")
        .unwrap();
    let server = KhiveMcpServer::new(runtime.clone()).unwrap();
    dispatch(
        &server,
        r#"create(kind="observation", content="before custom provider")"#,
    )
    .await;
    assert_eq!(vectors.count().await.unwrap(), 0);

    let calls = Arc::new(AtomicUsize::new(0));
    runtime
        .try_register_embedder(CountingProvider(calls.clone()))
        .unwrap();
    dispatch(
        &server,
        r#"create(kind="observation", content="after custom provider")"#,
    )
    .await;
    assert!(calls.load(Ordering::SeqCst) > 0);
    assert_eq!(vectors.count().await.unwrap(), 1);
    server.shutdown_audit_batch().await.unwrap();
}
