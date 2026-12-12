use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Default)]
struct LegacyHook(AtomicUsize);

#[async_trait]
impl KindHook for LegacyHook {
    async fn prepare_create(
        &self,
        _runtime: &KhiveRuntime,
        args: &mut Value,
    ) -> Result<(), RuntimeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        args["normalized"] = Value::Bool(true);
        if args["refuse"] == true {
            return Err(RuntimeError::InvalidInput("legacy refusal".into()));
        }
        Ok(())
    }
}

#[tokio::test]
async fn token_aware_default_preserves_legacy_mutation_and_refusal_once() {
    let runtime = KhiveRuntime::memory().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let hook = LegacyHook::default();
    for refuse in [false, true] {
        let mut args = serde_json::json!({"refuse": refuse});
        let result = hook
            .prepare_create_with_token(&runtime, &token, &mut args)
            .await;
        assert_eq!(
            args,
            serde_json::json!({"refuse": refuse, "normalized": true})
        );
        if refuse {
            let RuntimeError::InvalidInput(message) = result.unwrap_err() else {
                panic!("legacy refusal type must be preserved");
            };
            assert_eq!(message, "legacy refusal");
        } else {
            result.unwrap();
        }
    }
    assert_eq!(hook.0.load(Ordering::SeqCst), 2);
}

#[test]
fn default_visibility_exposes_the_stored_set_without_widening_active_scope() {
    let local = Namespace::local();
    let visible = Namespace::parse("visible-context").unwrap();
    let named = Namespace::parse("named-write").unwrap();
    let default = NamespaceToken::mint_with_visibility(
        local.clone(),
        vec![visible.clone()],
        crate::ActorRef::anonymous(),
    );
    assert_eq!(
        default.default_visible_namespaces(),
        default.visible_namespaces()
    );
    let explicit =
        NamespaceToken::mint_with_visibility(named.clone(), vec![], crate::ActorRef::anonymous())
            .with_default_visible(default.visible_namespaces().to_vec());
    assert_eq!(explicit.namespace(), &named);
    assert_eq!(explicit.visible_namespaces(), &[named]);
    assert_eq!(explicit.default_visible_namespaces(), &[local, visible]);
}
