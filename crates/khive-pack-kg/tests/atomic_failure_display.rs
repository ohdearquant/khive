//! Rollback replies retain the failing statement without exposing storage diagnostics.

use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
use serde_json::json;

#[tokio::test]
async fn single_and_keyed_bulk_create_hide_the_storage_failure_message() {
    for args in [
        json!({"kind":"observation", "content":"rollback witness", "skip_dedup_check":true}),
        json!({"items":[{"kind":"observation", "content":"rollback witness", "key":"rollback-key"}], "atomic":true}),
    ] {
        let runtime = KhiveRuntime::memory().unwrap();
        runtime.sql().writer().await.unwrap().execute_script(
            "CREATE TRIGGER refuse_note BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'private storage marker 6996'); END".into()
        ).await.unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        let registry = builder.build().unwrap();
        let error = registry.dispatch("create", args.clone()).await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("rolled back"), "{message}");
        assert!(message.contains("failed in storage"), "{message}");
        assert!(
            !message.contains("private storage marker 6996"),
            "{message}"
        );
        assert!(!message.contains("SqlError"), "{message}");
        assert!(runtime
            .list_notes(&token, None, 100, 0)
            .await
            .unwrap()
            .is_empty());

        runtime
            .sql()
            .writer()
            .await
            .unwrap()
            .execute_script("DROP TRIGGER refuse_note".into())
            .await
            .unwrap();
        registry.dispatch("create", args).await.unwrap();
        assert_eq!(
            runtime
                .list_notes(&token, None, 100, 0)
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
