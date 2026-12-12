//! Behaviour cases for [`NoteStore`].

use khive_storage::note::{
    FilterOp, Note, NoteFilter, NoteKeyAssignOutcome, NoteTagMode, PropertyFilter, SortDir,
};
use khive_storage::{
    DeleteMode, NoteStore, PageRequest, SqlValue, StorageCapability, StorageError, StorageResult,
};
use serde_json::json;
use uuid::Uuid;

use super::{SeedData, OTHER_NS, TEST_NS};

fn make_note(id: Uuid, namespace: &str, kind: &str, content: &str, created_at: i64) -> Note {
    Note {
        id,
        namespace: namespace.to_owned(),
        kind: kind.to_owned(),
        status: "active".to_owned(),
        name: None,
        content: content.to_owned(),
        salience: None,
        decay_factor: None,
        expires_at: None,
        properties: None,
        created_at,
        updated_at: created_at,
        deleted_at: None,
        key: None,
        version: 1,
    }
}

/// Create, read, update, property patching, soft-delete, and hard-delete round trip.
pub async fn create_get_update_delete(store: Box<dyn NoteStore>) -> StorageResult<()> {
    let id = Uuid::new_v4();
    let mut note = make_note(id, TEST_NS, "observation", "initial observation", 1_000)
        .with_name("First Note")
        .with_salience(0.75)
        .with_decay(0.25)
        .with_properties(json!({ "priority": 1, "tags": ["t1"] }));
    note.expires_at = Some(9_000);
    note.key = Some("obs:initial".to_owned());

    store.upsert_note(note).await?;

    let fetched = store
        .get_note(id)
        .await?
        .expect("upserted note must be readable");
    assert_eq!(fetched.id, id);
    assert_eq!(fetched.namespace, TEST_NS);
    assert_eq!(fetched.kind, "observation");
    assert_eq!(fetched.status, "active");
    assert_eq!(fetched.name.as_deref(), Some("First Note"));
    assert_eq!(fetched.content, "initial observation");
    assert_eq!(fetched.salience, Some(0.75));
    assert_eq!(fetched.decay_factor, Some(0.25));
    assert_eq!(fetched.expires_at, Some(9_000));
    assert_eq!(
        fetched.properties,
        Some(json!({ "priority": 1, "tags": ["t1"] }))
    );
    assert_eq!(fetched.key.as_deref(), Some("obs:initial"));
    assert_eq!(fetched.version, 1);
    assert!(fetched.deleted_at.is_none());

    // Update via upsert preserves the immutable key and advances version.
    let mut updated = fetched.clone();
    updated.content = "revised observation".to_owned();
    updated.updated_at = 2_000;
    updated.key = Some("obs:should-not-replace".to_owned());
    store.upsert_note(updated).await?;

    let reread = store
        .get_note(id)
        .await?
        .expect("updated note must remain readable");
    assert_eq!(reread.content, "revised observation");
    assert_eq!(reread.updated_at, 2_000);
    assert_eq!(
        reread.key.as_deref(),
        Some("obs:initial"),
        "immutable note key must survive updates"
    );
    assert!(reread.version >= 2);

    // Replace whole properties document in place.
    assert!(
        store
            .update_note_properties(id, Some(json!({ "priority": 5, "state": "open" })), 3_000)
            .await?
    );
    // Atomically set one top-level key without clobbering siblings.
    assert!(
        store
            .set_note_property(id, "owner", json!("team-a"), 3_500)
            .await?
    );
    let patched = store.get_note(id).await?.expect("patched note must exist");
    assert_eq!(
        patched.properties,
        Some(json!({ "priority": 5, "state": "open", "owner": "team-a" }))
    );
    assert_eq!(patched.updated_at, 3_500);

    // Conditional property patch: fails when precondition misses, succeeds when it matches.
    let miss_filter = NoteFilter {
        kind: Some("observation".into()),
        property_filters: vec![PropertyFilter {
            json_path: "$.state".into(),
            op: FilterOp::Eq,
            value: SqlValue::Text("closed".into()),
        }],
        ..Default::default()
    };
    assert!(
        !store
            .try_patch_note_property(id, TEST_NS, &miss_filter, "$.state", json!("done"), 4_000)
            .await?
    );

    let hit_filter = NoteFilter {
        kind: Some("observation".into()),
        property_filters: vec![PropertyFilter {
            json_path: "$.state".into(),
            op: FilterOp::Eq,
            value: SqlValue::Text("open".into()),
        }],
        ..Default::default()
    };
    assert!(
        store
            .try_patch_note_property(id, TEST_NS, &hit_filter, "$.state", json!("done"), 4_000)
            .await?
    );
    let after_cond = store.get_note(id).await?.expect("note must still exist");
    assert_eq!(
        after_cond.properties,
        Some(json!({ "priority": 5, "state": "done", "owner": "team-a" }))
    );

    // Soft-delete hides from get_note, remains visible to get_note_including_deleted.
    assert!(store.delete_note(id, DeleteMode::Soft).await?);
    assert!(store.get_note(id).await?.is_none());
    let tombstoned = store
        .get_note_including_deleted(id)
        .await?
        .expect("soft-deleted note must remain visible to get_note_including_deleted");
    assert!(tombstoned.deleted_at.is_some());

    // Hard-delete removes the row.
    assert!(store.delete_note(id, DeleteMode::Hard).await?);
    assert!(store.get_note_including_deleted(id).await?.is_none());

    Ok(())
}

/// Guarded note key assignment, live key lookup, and keyed cursor pagination.
pub async fn keys_assign_and_lookup(store: Box<dyn NoteStore>) -> StorageResult<()> {
    let n1 = make_note(Uuid::new_v4(), TEST_NS, "decision", "first", 1_000);
    let n2 = make_note(Uuid::new_v4(), TEST_NS, "decision", "second", 2_000);
    let n3 = make_note(Uuid::new_v4(), TEST_NS, "observation", "third", 3_000);

    store.upsert_note(n1.clone()).await?;
    store.upsert_note(n2.clone()).await?;
    store.upsert_note(n3.clone()).await?;

    // Assign key to unkeyed note.
    assert_eq!(
        store
            .assign_note_key_if_unset(n1.id, "doc/alpha", TEST_NS)
            .await?,
        NoteKeyAssignOutcome::Assigned
    );
    // Re-assigning the same note reports AlreadyKeyed with the existing key.
    assert_eq!(
        store
            .assign_note_key_if_unset(n1.id, "doc/other", TEST_NS)
            .await?,
        NoteKeyAssignOutcome::AlreadyKeyed {
            existing: "doc/alpha".to_owned(),
        }
    );
    // Another live note of the same namespace + kind cannot take the held key.
    assert_eq!(
        store
            .assign_note_key_if_unset(n2.id, "doc/alpha", TEST_NS)
            .await?,
        NoteKeyAssignOutcome::KeyTaken
    );
    // A different kind in the same namespace can hold the same key string.
    assert_eq!(
        store
            .assign_note_key_if_unset(n3.id, "doc/alpha", TEST_NS)
            .await?,
        NoteKeyAssignOutcome::Assigned
    );
    // Assign a distinct key to n2 for prefix paging.
    assert_eq!(
        store
            .assign_note_key_if_unset(n2.id, "doc/beta", TEST_NS)
            .await?,
        NoteKeyAssignOutcome::Assigned
    );
    // Missing note returns NotFound.
    assert_eq!(
        store
            .assign_note_key_if_unset(Uuid::new_v4(), "doc/missing", TEST_NS)
            .await?,
        NoteKeyAssignOutcome::NotFound
    );

    // Exact live key lookup with and without kind filter.
    let decisions = store
        .get_live_notes_by_key(TEST_NS, "doc/alpha", Some("decision"))
        .await?;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].id, n1.id);

    let any_kind = store
        .get_live_notes_by_key(TEST_NS, "doc/alpha", None)
        .await?;
    assert_eq!(any_kind.len(), 2);
    assert_eq!(any_kind[0].kind, "decision");
    assert_eq!(any_kind[1].kind, "observation");

    // Keyed prefix pagination visits every matching keyed note once.
    let mut visited = Vec::new();
    let mut after = None;
    loop {
        let (rows, next) = store
            .query_keyed_notes(
                TEST_NS,
                &NoteFilter::default(),
                "doc/",
                after.as_ref(),
                PageRequest {
                    offset: 0,
                    limit: 2,
                },
            )
            .await?;
        visited.extend(rows.into_iter().map(|n| n.id));
        match next {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    assert_eq!(visited.len(), 3);
    assert!(visited.contains(&n1.id));
    assert!(visited.contains(&n2.id));
    assert!(visited.contains(&n3.id));

    Ok(())
}

/// Note queries, property/tag/time filters, ordering (`created_at DESC, id ASC`),
/// offset pagination, bounded queries, and batch reads.
pub async fn query_filters_ordering_and_pagination(store: Box<dyn NoteStore>) -> StorageResult<()> {
    let id_1 = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0001);
    let id_2 = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0002);
    let id_3 = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0003);
    let id_4 = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0004);
    let id_5 = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0005);
    let id_other = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0006);
    let id_deleted = Uuid::from_u128(0x0020_0000_0000_4000_8000_0000_0000_0007);

    // id_2 and id_3 share created_at = 200 to verify `created_at DESC, id ASC` (id_2 before id_3).
    let notes = vec![
        make_note(id_1, TEST_NS, "observation", "one", 100)
            .with_properties(json!({ "priority": 30, "tags": ["alpha"] })),
        make_note(id_2, TEST_NS, "observation", "two", 200)
            .with_properties(json!({ "priority": 10, "tags": ["alpha", "beta"] })),
        make_note(id_3, TEST_NS, "decision", "three", 200)
            .with_properties(json!({ "priority": 20, "tags": ["beta"] })),
        make_note(id_4, TEST_NS, "observation", "four", 300)
            .with_properties(json!({ "priority": 40, "tags": ["gamma"] })),
        make_note(id_5, TEST_NS, "decision", "five", 400)
            .with_properties(json!({ "priority": 50, "tags": ["alpha", "gamma"] })),
        make_note(id_other, OTHER_NS, "observation", "other-ns", 500),
        make_note(id_deleted, TEST_NS, "observation", "deleted", 600),
    ];

    let summary = store.upsert_notes(notes).await?;
    assert_eq!(summary.attempted, 7);
    assert_eq!(summary.affected, 7);
    assert_eq!(summary.failed, 0);
    assert!(store.delete_note(id_deleted, DeleteMode::Soft).await?);

    // Default order: created_at DESC, id ASC.
    let expected = vec![id_5, id_4, id_2, id_3, id_1];

    let all = store
        .query_notes(
            TEST_NS,
            None,
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await?;
    assert_eq!(all.total, Some(5));
    assert_eq!(all.items.iter().map(|n| n.id).collect::<Vec<_>>(), expected);

    // Paginated walk across offset/limit slices.
    let mut paged = Vec::new();
    for offset in [0_u64, 2, 4, 6] {
        let page = store
            .query_notes(TEST_NS, None, PageRequest { offset, limit: 2 })
            .await?;
        assert_eq!(page.total, Some(5));
        paged.extend(page.items.into_iter().map(|n| n.id));
    }
    assert_eq!(paged, expected);

    // Counts by namespace and kind.
    assert_eq!(store.count_notes(TEST_NS, None).await?, 5);
    assert_eq!(store.count_notes(TEST_NS, Some("observation")).await?, 3);
    assert_eq!(store.count_notes(TEST_NS, Some("decision")).await?, 2);
    assert_eq!(store.count_notes(OTHER_NS, None).await?, 1);

    // Filtered query: property Gte + custom Asc sort on $.priority.
    let filter_priority = NoteFilter {
        property_filters: vec![PropertyFilter {
            json_path: "$.priority".into(),
            op: FilterOp::Gte,
            value: SqlValue::Integer(20),
        }],
        order_by: Some(("$.priority".into(), SortDir::Asc)),
        ..Default::default()
    };
    let by_priority = store
        .query_notes_filtered(TEST_NS, &filter_priority, PageRequest::default())
        .await?;
    assert_eq!(by_priority.total, Some(4));
    assert_eq!(
        by_priority.items.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![id_3, id_1, id_4, id_5]
    );

    // Tag filtering (All vs Any).
    let both_tags = store
        .query_notes_filtered(
            TEST_NS,
            &NoteFilter {
                tags: vec!["alpha".into(), "beta".into()],
                tag_mode: NoteTagMode::All,
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(both_tags.total, Some(1));
    assert_eq!(both_tags.items[0].id, id_2);

    // Created-at bounds + include_deleted.
    let bounded_time = store
        .query_notes_filtered(
            TEST_NS,
            &NoteFilter {
                min_created_at: Some(200),
                max_created_at: Some(300),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(bounded_time.total, Some(3));
    assert_eq!(
        bounded_time.items.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![id_4, id_2, id_3]
    );

    let with_deleted = store
        .query_notes_filtered(
            TEST_NS,
            &NoteFilter::default().include_deleted(),
            PageRequest::default(),
        )
        .await?;
    assert_eq!(with_deleted.total, Some(6));

    // Bounded query returns at most max_rows + 1 rows to signal overflow.
    let over_bound = store
        .query_notes_filtered_bounded(TEST_NS, &NoteFilter::default(), 3)
        .await?;
    assert_eq!(over_bound.len(), 4);

    // Batch fetch omits missing and soft-deleted ids.
    let batch = store
        .get_notes_batch(&[id_1, Uuid::new_v4(), id_deleted, id_5])
        .await?;
    let batch_ids: Vec<Uuid> = batch.iter().map(|n| n.id).collect();
    assert_eq!(batch_ids.len(), 2);
    assert!(batch_ids.contains(&id_1));
    assert!(batch_ids.contains(&id_5));

    Ok(())
}

/// Missing-id behaviour across note reads, single-note mutations, and atomic batch patch.
pub async fn missing_id_outcomes_and_errors(store: Box<dyn NoteStore>) -> StorageResult<()> {
    let missing = Uuid::new_v4();

    assert!(store.get_note(missing).await?.is_none());
    assert!(store.get_note_including_deleted(missing).await?.is_none());
    assert!(!store.delete_note(missing, DeleteMode::Soft).await?);
    assert!(!store.delete_note(missing, DeleteMode::Hard).await?);
    assert!(
        !store
            .update_note_properties(missing, Some(json!({ "k": 1 })), 1_000)
            .await?
    );
    assert!(
        !store
            .set_note_property(missing, "k", json!(1), 1_000)
            .await?
    );
    assert!(
        !store
            .try_patch_note_property(
                missing,
                TEST_NS,
                &NoteFilter::default(),
                "$.k",
                json!(1),
                1_000,
            )
            .await?
    );

    // Atomic batch patch refuses a missing id with StorageError::Conflict
    // (which SQLite wraps in a WriterTaskRequestFailed transaction envelope).
    match store
        .patch_note_property_atomic(
            vec![missing],
            TEST_NS,
            &NoteFilter::default(),
            "$.k",
            json!(1),
            1_000,
        )
        .await
    {
        Err(err @ StorageError::Unsupported { .. }) => return Err(err),
        Err(err) => {
            let mut inner: &StorageError = &err;
            while let StorageError::WriterTaskRequestFailed { source, .. }
            | StorageError::SqliteWrite { source, .. } = inner
            {
                inner = source;
            }
            match inner {
                StorageError::Conflict { capability, .. } => {
                    assert_eq!(*capability, StorageCapability::Notes);
                }
                other => panic!("expected Conflict for missing note id, got {other:?}"),
            }
        }
        Ok(()) => panic!("expected Conflict for missing note id, got Ok(())"),
    }

    Ok(())
}

/// Read-only queries and key lookup against the seeded note fixture.
pub async fn seeded_reads_and_key_lookup(
    store: Box<dyn NoteStore>,
    seed: SeedData,
) -> StorageResult<()> {
    let alpha = store
        .get_note(seed.note_alpha)
        .await?
        .expect("seeded live note must exist");
    assert_eq!(alpha.id, seed.note_alpha);
    assert_eq!(alpha.namespace, TEST_NS);
    assert_eq!(alpha.kind, "observation");
    assert_eq!(alpha.content, "seeded alpha note");
    assert_eq!(alpha.key.as_deref(), Some("seed/alpha"));

    assert!(store.get_note(seed.note_deleted).await?.is_none());
    let deleted = store
        .get_note_including_deleted(seed.note_deleted)
        .await?
        .expect("seeded soft-deleted note must remain visible to including_deleted");
    assert!(deleted.deleted_at.is_some());

    // Seeded live notes in TEST_NS: note_alpha (1_000), note_beta (2_000), note_gamma (2_000).
    // Default order is created_at DESC, id ASC -> note_beta before note_gamma, then note_alpha.
    let page = store
        .query_notes(
            TEST_NS,
            None,
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await?;
    assert_eq!(page.total, Some(3));
    assert_eq!(
        page.items.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![seed.note_beta, seed.note_gamma, seed.note_alpha]
    );

    assert_eq!(store.count_notes(TEST_NS, None).await?, 3);
    assert_eq!(store.count_notes(TEST_NS, Some("decision")).await?, 1);

    let keyed = store
        .get_live_notes_by_key(TEST_NS, "seed/alpha", Some("observation"))
        .await?;
    assert_eq!(keyed.len(), 1);
    assert_eq!(keyed[0].id, seed.note_alpha);

    Ok(())
}
