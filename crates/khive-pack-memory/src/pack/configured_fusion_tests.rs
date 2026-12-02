use super::*;
use khive_brain_core::{BalancedRecallState, PackTunable};
use khive_fusion::FusionStrategy;
use khive_runtime::{MemorySectionConfig, RuntimeConfig};

fn pack_with(fusion_strategy: Option<&str>) -> MemoryPack {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        memory: MemorySectionConfig {
            fusion_strategy: fusion_strategy.map(str::to_owned),
        },
        packs: vec!["kg".into(), "memory".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("isolated memory runtime");
    MemoryPack::new(runtime)
}

#[test]
#[serial_test::serial(config_ledger)]
fn configured_fusion_strategy_is_the_recall_default() {
    assert!(matches!(
        pack_with(Some("vector_only")).active_config().fuse_strategy,
        FusionStrategy::VectorOnly
    ));
    assert!(matches!(
        pack_with(Some("keyword_only"))
            .active_config()
            .fuse_strategy,
        FusionStrategy::KeywordOnly
    ));
    assert!(matches!(
        pack_with(Some("union")).active_config().fuse_strategy,
        FusionStrategy::Union
    ));
}

#[test]
#[serial_test::serial(config_ledger)]
fn no_configured_strategy_keeps_the_built_in_default() {
    assert!(matches!(
        pack_with(None).active_config().fuse_strategy,
        FusionStrategy::Rrf { k: 10 }
    ));
    // Naming rrf keeps the configured constant, as a request naming rrf does.
    assert!(matches!(
        pack_with(Some("rrf")).active_config().fuse_strategy,
        FusionStrategy::Rrf { k: 10 }
    ));
}

#[test]
#[serial_test::serial(config_ledger)]
fn a_request_strategy_still_applies_over_the_configured_default() {
    let mut cfg = pack_with(Some("vector_only")).active_config();
    crate::handlers::apply_requested_fusion_strategy(&mut cfg, Some("union"))
        .expect("a known request strategy applies");
    assert!(matches!(cfg.fuse_strategy, FusionStrategy::Union));
}

#[test]
#[serial_test::serial(config_ledger)]
fn brain_tuning_keeps_the_configured_strategy() {
    let pack = pack_with(Some("keyword_only"));
    let projected = pack.project_config(&BalancedRecallState::new(100));
    pack.apply_config(projected)
        .expect("projected config applies");
    assert!(matches!(
        pack.active_config().fuse_strategy,
        FusionStrategy::KeywordOnly
    ));
}

#[test]
#[serial_test::serial(config_ledger)]
fn an_unknown_hand_built_strategy_keeps_the_built_in_default() {
    assert!(matches!(
        pack_with(Some("not-a-strategy"))
            .active_config()
            .fuse_strategy,
        FusionStrategy::Rrf { k: 10 }
    ));
}
