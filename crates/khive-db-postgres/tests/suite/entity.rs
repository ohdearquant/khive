//! Behaviour cases for [`EntityStore`].

use khive_storage::{
    DeleteMode, Entity, EntityAlias, EntityAliasOrigin, EntityFilter, EntityKeyHolder, EntityStore,
    PageRequest, SqlValue, StorageResult,
};
use serde_json::json;
use uuid::Uuid;

use super::{SeedData, OTHER_NS, TEST_NS};

fn make_entity(id: Uuid, namespace: &str, kind: &str, name: &str, created_at: i64) -> Entity {
    Entity::minimal(id, namespace, kind, name, created_at, created_at)
}

/// Create, read, update, soft-delete, and hard-delete round trip.
pub async fn create_get_update_delete(store: Box<dyn EntityStore>) -> StorageResult<()> {
    let id = Uuid::new_v4();
    let entity = make_entity(id, TEST_NS, "concept", "Alpha", 1_000)
        .with_entity_type(Some("term"))
        .with_description("initial description")
        .with_properties(json!({ "rank": 1, "domain": "math" }))
        .with_tags(vec!["core".into(), "v1".into()]);

    store.upsert_entity(entity.clone()).await?;

    let fetched = store
        .get_entity(id)
        .await?
        .expect("upserted entity must be readable");
    assert_eq!(fetched.id, id);
    assert_eq!(fetched.namespace, TEST_NS);
    assert_eq!(fetched.kind, "concept");
    assert_eq!(fetched.entity_type.as_deref(), Some("term"));
    assert_eq!(fetched.name, "Alpha");
    assert_eq!(fetched.description.as_deref(), Some("initial description"));
    assert_eq!(
        fetched.properties,
        Some(json!({ "rank": 1, "domain": "math" }))
    );
    assert_eq!(fetched.tags, vec!["core".to_owned(), "v1".to_owned()]);
    assert_eq!(fetched.created_at, 1_000);
    assert_eq!(fetched.updated_at, 1_000);
    assert_eq!(fetched.version, 1);
    assert!(fetched.deleted_at.is_none());

    // Update via upsert advances version and replaces fields.
    let mut updated = fetched.clone();
    updated.name = "Alpha Prime".to_owned();
    updated.description = Some("updated description".to_owned());
    updated.properties = Some(json!({ "rank": 2, "domain": "math" }));
    updated.tags = vec!["core".into(), "v2".into()];
    updated.updated_at = 2_000;
    store.upsert_entity(updated).await?;

    let reread = store
        .get_entity(id)
        .await?
        .expect("updated entity must remain readable");
    assert_eq!(reread.name, "Alpha Prime");
    assert_eq!(reread.description.as_deref(), Some("updated description"));
    assert_eq!(
        reread.properties,
        Some(json!({ "rank": 2, "domain": "math" }))
    );
    assert_eq!(reread.tags, vec!["core".to_owned(), "v2".to_owned()]);
    assert_eq!(reread.updated_at, 2_000);
    assert_eq!(reread.version, 2);

    // Soft-delete hides from get_entity but keeps row in get_entity_including_deleted.
    assert!(store.delete_entity(id, DeleteMode::Soft).await?);
    assert!(store.get_entity(id).await?.is_none());
    let tombstoned = store
        .get_entity_including_deleted(id)
        .await?
        .expect("soft-deleted entity must remain visible to get_entity_including_deleted");
    assert!(tombstoned.deleted_at.is_some());
    assert_eq!(tombstoned.version, 3);

    // A second soft-delete is a no-op returning false.
    assert!(!store.delete_entity(id, DeleteMode::Soft).await?);

    // Hard-delete removes the row completely.
    assert!(store.delete_entity(id, DeleteMode::Hard).await?);
    assert!(store.get_entity_including_deleted(id).await?.is_none());
    assert!(!store.delete_entity(id, DeleteMode::Hard).await?);

    Ok(())
}

/// Batch upsert and filtered counting across kinds, types, tags, and namespaces.
pub async fn batch_upsert_and_count(store: Box<dyn EntityStore>) -> StorageResult<()> {
    let e1 = make_entity(Uuid::new_v4(), TEST_NS, "concept", "One", 100)
        .with_entity_type(Some("term"))
        .with_tags(vec!["alpha".into()]);
    let e2 = make_entity(Uuid::new_v4(), TEST_NS, "document", "Two", 200)
        .with_entity_type(Some("spec"))
        .with_tags(vec!["beta".into()]);
    let e3 = make_entity(Uuid::new_v4(), OTHER_NS, "concept", "Three", 300)
        .with_entity_type(Some("term"))
        .with_tags(vec!["alpha".into()]);

    let summary = store.upsert_entities(vec![e1, e2, e3]).await?;
    assert_eq!(summary.attempted, 3);
    assert_eq!(summary.affected, 3);
    assert_eq!(summary.failed, 0);

    assert_eq!(
        store
            .count_entities(TEST_NS, EntityFilter::default())
            .await?,
        2
    );
    assert_eq!(
        store
            .count_entities(OTHER_NS, EntityFilter::default())
            .await?,
        1
    );
    assert_eq!(
        store
            .count_entities(
                TEST_NS,
                EntityFilter {
                    kinds: vec!["concept".into()],
                    ..Default::default()
                },
            )
            .await?,
        1
    );
    assert_eq!(
        store
            .count_entities(
                TEST_NS,
                EntityFilter {
                    entity_types: vec!["spec".into()],
                    ..Default::default()
                },
            )
            .await?,
        1
    );
    assert_eq!(
        store
            .count_entities(
                TEST_NS,
                EntityFilter {
                    tags_any: vec!["alpha".into()],
                    ..Default::default()
                },
            )
            .await?,
        1
    );
    assert_eq!(
        store
            .count_entities(
                TEST_NS,
                EntityFilter {
                    namespaces: vec![TEST_NS.into(), OTHER_NS.into()],
                    ..Default::default()
                },
            )
            .await?,
        3
    );

    Ok(())
}

/// Entity filters, deterministic ordering (`created_at DESC, id DESC`), offset
/// pagination, and insertion-sequence seek pagination.
pub async fn query_filters_ordering_and_pagination(
    store: Box<dyn EntityStore>,
) -> StorageResult<()> {
    // Explicit IDs with deterministic order for tie-breaking when created_at matches.
    let id_1 = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0001);
    let id_2 = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0002);
    let id_3 = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0003);
    let id_4 = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0004);
    let id_5 = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0005);
    let id_other = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0006);
    let id_deleted = Uuid::from_u128(0x0010_0000_0000_4000_8000_0000_0000_0007);

    // id_2 and id_3 share created_at = 200 to verify id DESC tie-break (id_3 before id_2).
    let entities = vec![
        make_entity(id_1, TEST_NS, "concept", "Gamma", 100)
            .with_entity_type(Some("term"))
            .with_properties(json!({ "tier": "bronze", "score": 10 }))
            .with_tags(vec!["t1".into()]),
        make_entity(id_2, TEST_NS, "concept", "Beta", 200)
            .with_entity_type(Some("term"))
            .with_properties(json!({ "tier": "silver", "score": 20 }))
            .with_tags(vec!["t1".into(), "t2".into()]),
        make_entity(id_3, TEST_NS, "document", "Beta Spec", 200)
            .with_entity_type(Some("spec"))
            .with_properties(json!({ "tier": "silver", "score": 30 }))
            .with_tags(vec!["t2".into()]),
        make_entity(id_4, TEST_NS, "concept", "Alpha", 300)
            .with_entity_type(Some("term"))
            .with_properties(json!({ "tier": "gold", "score": 40 }))
            .with_tags(vec!["t3".into()]),
        make_entity(id_5, TEST_NS, "concept", "alpha", 400)
            .with_entity_type(Some("term"))
            .with_properties(json!({ "tier": "gold", "score": 50 })),
        make_entity(id_other, OTHER_NS, "concept", "Outside", 500),
        make_entity(id_deleted, TEST_NS, "concept", "Tombstoned", 600),
    ];

    for entity in entities {
        store.upsert_entity(entity).await?;
    }
    assert!(store.delete_entity(id_deleted, DeleteMode::Soft).await?);

    let expected_order = vec![id_5, id_4, id_3, id_2, id_1];

    // Full page verifies default order and exact total.
    let all = store
        .query_entities(
            TEST_NS,
            EntityFilter::default(),
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await?;
    assert_eq!(all.total, Some(5));
    let actual_order: Vec<Uuid> = all.items.iter().map(|e| e.id).collect();
    assert_eq!(actual_order, expected_order);

    // Offset pagination walks the same order cleanly without overlap or gaps.
    let mut paged = Vec::new();
    for offset in [0_u64, 2, 4, 6] {
        let page = store
            .query_entities(
                TEST_NS,
                EntityFilter::default(),
                PageRequest { offset, limit: 2 },
            )
            .await?;
        assert_eq!(page.total, Some(5));
        paged.extend(page.items.into_iter().map(|e| e.id));
    }
    assert_eq!(paged, expected_order);

    // Case-sensitive exact name match distinguishes "Alpha" from "alpha".
    let exact = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                name_exact: Some("Alpha".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(exact.total, Some(1));
    assert_eq!(exact.items[0].id, id_4);

    // Prefix match ranks an exact ASCII-case-insensitive match first, then created_at DESC, id DESC.
    let prefix = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                name_prefix: Some("Beta".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    let prefix_ids: Vec<Uuid> = prefix.items.iter().map(|e| e.id).collect();
    assert_eq!(prefix_ids, vec![id_2, id_3]);

    // Case-insensitive batched name lookup returns one representative per folded candidate.
    let ci = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                names_ci: vec!["ALPHA".into(), "gamma".into()],
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(ci.items.len(), 2);

    // Property equality and tag filters.
    let prop = store
        .query_entities(
            TEST_NS,
            EntityFilter::default().property_eq("$.tier", SqlValue::Text("silver".into())),
            PageRequest::default(),
        )
        .await?;
    let prop_ids: Vec<Uuid> = prop.items.iter().map(|e| e.id).collect();
    assert_eq!(prop_ids, vec![id_3, id_2]);

    // Tombstone selectors: All and Only.
    let with_tombstones = store
        .query_entities(
            TEST_NS,
            EntityFilter::default().include_tombstones(),
            PageRequest::default(),
        )
        .await?;
    assert_eq!(with_tombstones.total, Some(6));
    let only_tombstones = store
        .query_entities(
            TEST_NS,
            EntityFilter::default().tombstoned_only(),
            PageRequest::default(),
        )
        .await?;
    assert_eq!(only_tombstones.total, Some(1));
    assert_eq!(only_tombstones.items[0].id, id_deleted);

    // Seek pagination follows insertion order without gaps or duplicates.
    let mut seek_ids = Vec::new();
    let mut cursor = None;
    loop {
        let page = store
            .query_entities_after(TEST_NS, EntityFilter::default(), cursor, 2)
            .await?;
        seek_ids.extend(page.items.iter().map(|e| e.id));
        match page.next_after {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seek_ids, vec![id_1, id_2, id_3, id_4, id_5]);

    Ok(())
}

/// Fetching a missing entity id returns `Ok(None)`.
pub async fn get_missing_id(store: Box<dyn EntityStore>) -> StorageResult<()> {
    let missing = Uuid::new_v4();
    assert!(store.get_entity(missing).await?.is_none());
    Ok(())
}

/// Fetching a missing entity id including deleted rows returns `Ok(None)`.
pub async fn get_including_deleted_missing_id(store: Box<dyn EntityStore>) -> StorageResult<()> {
    let missing = Uuid::new_v4();
    assert!(store.get_entity_including_deleted(missing).await?.is_none());
    Ok(())
}

/// Deleting a missing entity id returns `Ok(false)` in both modes.
pub async fn delete_missing_id(store: Box<dyn EntityStore>) -> StorageResult<()> {
    let missing = Uuid::new_v4();
    assert!(!store.delete_entity(missing, DeleteMode::Soft).await?);
    assert!(!store.delete_entity(missing, DeleteMode::Hard).await?);
    Ok(())
}

/// Seeded live entity read returns every persisted field and sorted aliases.
pub async fn seeded_get_live_with_aliases(
    store: Box<dyn EntityStore>,
    seed: SeedData,
) -> StorageResult<()> {
    let entity = store
        .get_entity(seed.entity_alpha)
        .await?
        .expect("seeded live entity must exist");
    assert_eq!(entity.id, seed.entity_alpha);
    assert_eq!(entity.namespace, TEST_NS);
    assert_eq!(entity.kind, "concept");
    assert_eq!(entity.entity_type.as_deref(), Some("term"));
    assert_eq!(entity.name, "Alpha");
    assert_eq!(entity.description.as_deref(), Some("first seeded concept"));
    assert_eq!(entity.properties, Some(json!({ "tier": "gold" })));
    assert_eq!(entity.tags, vec!["core".to_owned(), "seed".to_owned()]);
    assert_eq!(entity.created_at, 1_000);
    assert_eq!(entity.updated_at, 1_500);
    assert_eq!(entity.version, 1);
    assert!(entity.deleted_at.is_none());
    assert_eq!(
        entity.aliases,
        vec![
            EntityAlias {
                alias: "AlphaAlt".to_owned(),
                origin: EntityAliasOrigin::Rename,
            },
            EntityAlias {
                alias: "alpha-short".to_owned(),
                origin: EntityAliasOrigin::Caller,
            },
            EntityAlias {
                alias: "shared-alias".to_owned(),
                origin: EntityAliasOrigin::Merge,
            },
        ]
    );
    Ok(())
}

/// Seeded soft-deleted entity is hidden by `get_entity` and visible to
/// `get_entity_including_deleted`.
pub async fn seeded_get_soft_deleted(
    store: Box<dyn EntityStore>,
    seed: SeedData,
) -> StorageResult<()> {
    assert!(store.get_entity(seed.entity_deleted).await?.is_none());
    let deleted = store
        .get_entity_including_deleted(seed.entity_deleted)
        .await?
        .expect("seeded soft-deleted entity must be visible to including_deleted");
    assert_eq!(deleted.id, seed.entity_deleted);
    assert_eq!(deleted.name, "Deleted");
    assert_eq!(deleted.deleted_at, Some(5_000));
    assert_eq!(deleted.version, 2);
    Ok(())
}

/// Key lookup matches live held keys scoped by namespace and kind, ignores
/// released keys, and resolves reclaimed keys to the new live holder.
pub async fn seeded_key_lookup(store: Box<dyn EntityStore>, seed: SeedData) -> StorageResult<()> {
    let alpha = store
        .get_entity_by_key(TEST_NS, "concept", "key-alpha")
        .await?
        .expect("held key must resolve to live entity");
    assert_eq!(alpha.id, seed.entity_alpha);

    // Namespace and kind scoping.
    assert!(store
        .get_entity_by_key(OTHER_NS, "concept", "key-alpha")
        .await?
        .is_none());
    assert!(store
        .get_entity_by_key(TEST_NS, "document", "key-alpha")
        .await?
        .is_none());
    assert!(store
        .get_entity_by_key(TEST_NS, "concept", "key-does-not-exist")
        .await?
        .is_none());

    // Released key on a soft-deleted entity is no longer live.
    assert!(store
        .get_entity_by_key(TEST_NS, "concept", "key-released-only")
        .await?
        .is_none());

    // Key released by the deleted entity and reclaimed by entity_beta resolves to entity_beta.
    let reclaimed = store
        .get_entity_by_key(TEST_NS, "concept", "key-reclaimed")
        .await?
        .expect("reclaimed key must resolve to new live holder");
    assert_eq!(reclaimed.id, seed.entity_beta);

    Ok(())
}

/// `taken_entity_keys` reports keys a deleted entity released that another live
/// entity now holds, and returns an empty list for other entities or missing ids.
pub async fn seeded_taken_keys(store: Box<dyn EntityStore>, seed: SeedData) -> StorageResult<()> {
    let taken = store.taken_entity_keys(seed.entity_deleted).await?;
    assert_eq!(
        taken,
        vec![EntityKeyHolder {
            kind: "concept".to_owned(),
            key: "key-reclaimed".to_owned(),
            holder_id: seed.entity_beta,
        }]
    );
    assert!(store.taken_entity_keys(seed.entity_alpha).await?.is_empty());
    assert!(store.taken_entity_keys(Uuid::new_v4()).await?.is_empty());
    Ok(())
}

/// Exact name-or-alias lookup matches both canonical names and aliases
/// case-sensitively and returns each matching entity once.
pub async fn seeded_alias_lookup(store: Box<dyn EntityStore>, seed: SeedData) -> StorageResult<()> {
    // Match by alias.
    let by_alias = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                name_or_alias_exact: Some("alpha-short".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(by_alias.total, Some(1));
    assert_eq!(by_alias.items[0].id, seed.entity_alpha);

    // Match by canonical name.
    let by_name = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                name_or_alias_exact: Some("Alpha".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(by_name.total, Some(1));
    assert_eq!(by_name.items[0].id, seed.entity_alpha);

    // Case-sensitive: different casing matches nothing.
    let wrong_case = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                name_or_alias_exact: Some("ALPHA-SHORT".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(wrong_case.total, Some(0));
    assert!(wrong_case.items.is_empty());

    // Shared alias matches both holders, ordered by created_at DESC, id DESC.
    let shared = store
        .query_entities(
            TEST_NS,
            EntityFilter {
                name_or_alias_exact: Some("shared-alias".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(shared.total, Some(2));
    let ids: Vec<Uuid> = shared.items.iter().map(|e| e.id).collect();
    assert_eq!(ids, vec![seed.entity_beta, seed.entity_alpha]);

    let shared_count = store
        .count_entities(
            TEST_NS,
            EntityFilter {
                name_or_alias_exact: Some("shared-alias".into()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(shared_count, 2);

    Ok(())
}

/// Seeded entity list ordering (`created_at DESC, id DESC`) and pagination.
pub async fn seeded_query_ordering_and_pagination(
    store: Box<dyn EntityStore>,
    seed: SeedData,
) -> StorageResult<()> {
    // Seeded live entities in TEST_NS:
    // entity_alpha (created_at=1_000), entity_beta (created_at=2_000), entity_gamma (created_at=2_000).
    // Tie-break on created_at=2_000 puts entity_gamma (larger id) before entity_beta.
    let page1 = store
        .query_entities(
            TEST_NS,
            EntityFilter::default(),
            PageRequest {
                offset: 0,
                limit: 2,
            },
        )
        .await?;
    assert_eq!(page1.total, Some(3));
    assert_eq!(
        page1.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![seed.entity_gamma, seed.entity_beta]
    );

    let page2 = store
        .query_entities(
            TEST_NS,
            EntityFilter::default(),
            PageRequest {
                offset: 2,
                limit: 2,
            },
        )
        .await?;
    assert_eq!(page2.total, Some(3));
    assert_eq!(
        page2.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![seed.entity_alpha]
    );

    Ok(())
}
