//! Behaviour cases for [`EventStore`].

use std::collections::BTreeMap;

use khive_storage::event::{EventGroupBy, EventPageQuery};
use khive_storage::{
    Event, EventFilter, EventStore, PageRequest, SqlValue, StorageError, StorageResult,
};
use khive_types::{EventKind, EventOutcome, SubstrateKind};
use serde_json::json;
use uuid::Uuid;

use super::{SeedData, OTHER_NS, TEST_NS};

fn make_event(
    id: Uuid,
    namespace: &str,
    verb: &str,
    kind: EventKind,
    substrate: SubstrateKind,
    actor: &str,
    created_at: i64,
) -> Event {
    Event {
        id,
        namespace: namespace.to_owned(),
        verb: verb.to_owned(),
        substrate,
        actor: actor.to_owned(),
        kind,
        outcome: EventOutcome::Success,
        payload: json!({}),
        payload_schema_version: 1,
        profile_state_version: None,
        duration_us: 0,
        target_id: None,
        session_id: None,
        aggregate_kind: None,
        aggregate_id: None,
        created_at,
        op_index: None,
        ref_resolution: None,
    }
}

/// Append a single event, read it back with exact field equality, and reject
/// a duplicate id.
pub async fn append_and_get(store: Box<dyn EventStore>) -> StorageResult<()> {
    let id = Uuid::new_v4();
    let target = Uuid::new_v4();
    let session = Uuid::new_v4();
    let aggregate = Uuid::new_v4();

    let event = make_event(
        id,
        TEST_NS,
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "caller:a",
        10_000,
    )
    .with_outcome(EventOutcome::Success)
    .with_payload(json!({ "kind": "concept", "count": 1 }))
    .with_payload_schema_version(2)
    .with_profile_state_version(7)
    .with_duration_us(420)
    .with_target(target)
    .with_session_id(session)
    .with_aggregate("entity", aggregate);

    store.append_event(event.clone()).await?;

    let fetched = store
        .get_event(id)
        .await?
        .expect("appended event must be readable");
    assert_eq!(fetched, event);

    // Appending a duplicate id must fail (not silently succeed).
    match store.append_event(event).await {
        Err(err @ StorageError::Unsupported { .. }) => return Err(err),
        Err(_) => {}
        Ok(()) => panic!("duplicate event id append must return an error"),
    }

    Ok(())
}

/// Batch append, filters, ordering (`created_at DESC, id DESC`), offset
/// pagination, grouped counts, and ascending seek pagination.
pub async fn batch_append_query_ordering_and_pagination(
    store: Box<dyn EventStore>,
) -> StorageResult<()> {
    let e1 = Uuid::from_u128(0x0050_0000_0000_4000_8000_0000_0000_0001);
    let e2 = Uuid::from_u128(0x0050_0000_0000_4000_8000_0000_0000_0002);
    let e3 = Uuid::from_u128(0x0050_0000_0000_4000_8000_0000_0000_0003);
    let e4 = Uuid::from_u128(0x0050_0000_0000_4000_8000_0000_0000_0004);
    let e5 = Uuid::from_u128(0x0050_0000_0000_4000_8000_0000_0000_0005);
    let e_other = Uuid::from_u128(0x0050_0000_0000_4000_8000_0000_0000_0006);

    let session_a = Uuid::new_v4();
    let target_x = Uuid::new_v4();

    // e2 and e3 share created_at = 2_000 to verify `created_at DESC, id DESC` (e3 before e2).
    let batch = vec![
        make_event(
            e1,
            TEST_NS,
            "create",
            EventKind::EntityCreated,
            SubstrateKind::Entity,
            "actor:a",
            1_000,
        )
        .with_target(target_x)
        .with_session_id(session_a)
        .with_payload(json!({ "stage": "init" })),
        make_event(
            e2,
            TEST_NS,
            "search",
            EventKind::SearchExecuted,
            SubstrateKind::Note,
            "actor:b",
            2_000,
        )
        .with_session_id(session_a)
        .with_payload(json!({ "stage": "query" })),
        make_event(
            e3,
            TEST_NS,
            "create",
            EventKind::NoteCreated,
            SubstrateKind::Note,
            "actor:a",
            2_000,
        )
        .with_outcome(EventOutcome::Error)
        .with_payload(json!({ "stage": "query" })),
        make_event(
            e4,
            TEST_NS,
            "update",
            EventKind::EntityUpdated,
            SubstrateKind::Entity,
            "actor:a",
            3_000,
        )
        .with_target(target_x)
        .with_payload(json!({ "stage": "finish" })),
        make_event(
            e5,
            TEST_NS,
            "search",
            EventKind::SearchExecuted,
            SubstrateKind::Entity,
            "actor:b",
            4_000,
        )
        .with_payload(json!({ "stage": "finish" })),
        make_event(
            e_other,
            OTHER_NS,
            "create",
            EventKind::EntityCreated,
            SubstrateKind::Entity,
            "actor:a",
            5_000,
        ),
    ];

    let summary = store.append_events(batch).await?;
    assert_eq!(summary.attempted, 6);
    assert_eq!(summary.affected, 6);
    assert_eq!(summary.failed, 0);

    // Scoped to TEST_NS: 5 events ordered by created_at DESC, id DESC; total is None.
    let expected = vec![e5, e4, e3, e2, e1];
    let all = store
        .query_events(
            EventFilter::default(),
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await?;
    assert_eq!(all.total, None);
    assert_eq!(all.items.iter().map(|e| e.id).collect::<Vec<_>>(), expected);

    // Offset pagination walks the exact order without overlap.
    let mut paged = Vec::new();
    for offset in [0_u64, 2, 4, 6] {
        let page = store
            .query_events(EventFilter::default(), PageRequest { offset, limit: 2 })
            .await?;
        paged.extend(page.items.into_iter().map(|e| e.id));
    }
    assert_eq!(paged, expected);

    // Filters: verb, kind, substrate, actor, target_id, session_id, outcome, time window, payload_eq.
    let by_target = store
        .query_events(
            EventFilter {
                target_id: Some(target_x),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        by_target.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e4, e1]
    );

    let by_session = store
        .query_events(
            EventFilter {
                session_id: Some(session_a),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        by_session.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e2, e1]
    );

    let failed_only = store
        .query_events(
            EventFilter::default().outcome(EventOutcome::Error),
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        failed_only.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e3]
    );

    let by_payload = store
        .query_events(
            EventFilter::default().payload_eq("$.stage", SqlValue::Text("query".into())),
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        by_payload.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e3, e2]
    );

    // Time window bounds are strict (`created_at > after AND created_at < before`).
    let windowed = store
        .query_events(
            EventFilter {
                after: Some(1_000),
                before: Some(4_000),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        windowed.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e4, e3, e2]
    );

    // Counts and grouped counts.
    assert_eq!(store.count_events(EventFilter::default()).await?, 5);
    assert_eq!(
        store
            .count_events(EventFilter {
                actors: vec!["actor:a".into()],
                ..Default::default()
            })
            .await?,
        3
    );

    let by_verb = store
        .count_events_grouped(EventFilter::default(), EventGroupBy::Verb)
        .await?;
    assert_eq!(
        by_verb,
        BTreeMap::from([
            ("create".to_owned(), 2),
            ("search".to_owned(), 2),
            ("update".to_owned(), 1),
        ])
    );

    // Ascending keyset seek pagination via query_event_page.
    let mut asc_ids = Vec::new();
    let mut after_key = None;
    loop {
        let window = store
            .query_event_page(EventPageQuery {
                since_us: 0,
                until_us: 10_000,
                kinds: vec![],
                actors: vec![],
                exclude_namespaces: vec![],
                after: after_key.clone(),
                max_rows: 2,
            })
            .await?;
        if window.rows.is_empty() {
            break;
        }
        after_key = window.rows.last().map(|row| row.order_key.clone());
        asc_ids.extend(window.rows.into_iter().map(|row| row.event.id));
    }
    assert_eq!(asc_ids, vec![e1, e2, e3, e4, e5]);

    Ok(())
}

/// Fetching a missing event id returns `Ok(None)`.
pub async fn get_missing_id(store: Box<dyn EventStore>) -> StorageResult<()> {
    assert!(store.get_event(Uuid::new_v4()).await?.is_none());
    Ok(())
}

/// Read-only event fetches, filtered queries, counts, and ascending seek
/// pagination against the seeded event fixture.
pub async fn seeded_reads_and_queries(
    store: Box<dyn EventStore>,
    seed: SeedData,
) -> StorageResult<()> {
    let one = store
        .get_event(seed.event_one)
        .await?
        .expect("seeded event must exist");
    assert_eq!(one.id, seed.event_one);
    assert_eq!(one.namespace, TEST_NS);
    assert_eq!(one.verb, "create");
    assert_eq!(one.actor, "actor:alpha");
    assert_eq!(one.session_id, Some(seed.event_session));
    assert_eq!(one.target_id, Some(seed.event_target));

    // Seeded events in TEST_NS: event_one (1_000), event_two (2_000), event_three (2_000).
    // Default order is created_at DESC, id DESC -> event_three, event_two, event_one.
    let page = store
        .query_events(
            EventFilter::default(),
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await?;
    assert_eq!(
        page.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![seed.event_three, seed.event_two, seed.event_one]
    );

    assert_eq!(store.count_events(EventFilter::default()).await?, 3);

    let grouped = store
        .count_events_grouped(EventFilter::default(), EventGroupBy::Actor)
        .await?;
    assert_eq!(
        grouped,
        BTreeMap::from([("actor:alpha".to_owned(), 2), ("actor:beta".to_owned(), 1),])
    );

    let window = store
        .query_event_page(EventPageQuery {
            since_us: 0,
            until_us: 10_000,
            kinds: vec![],
            actors: vec![],
            exclude_namespaces: vec![],
            after: None,
            max_rows: 10,
        })
        .await?;
    assert_eq!(
        window.rows.iter().map(|r| r.event.id).collect::<Vec<_>>(),
        vec![seed.event_one, seed.event_two, seed.event_three]
    );

    Ok(())
}
