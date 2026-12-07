//! Batch provenance retains the point-read evidence while amortizing admission.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::*;
use crate::pool::{ConnectionPool, PoolConfig};

const MODEL: &str = "provenance_batch";
const NAMESPACE: &str = "ns:batch";

struct Fixture {
    pool: Arc<ConnectionPool>,
    store: SqliteVecStore,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new(sidecar: bool) -> Self {
        crate::extension::ensure_extensions_loaded();
        let directory = tempfile::tempdir().unwrap();
        let pool = Arc::new(
            ConnectionPool::new(PoolConfig {
                path: Some(directory.path().join("provenance.db")),
                write_queue_enabled: Some(false),
                write_routing_strict: false,
                volume_lock_dir: Some(directory.path().join("locks")),
                disk_guard_config: Some(crate::disk_guard_config::EffectiveDiskGuardConfig {
                    reserve_bytes: 0,
                    ..Default::default()
                }),
                ..PoolConfig::for_test()
            })
            .unwrap(),
        );
        pool.writer()
            .unwrap()
            .autocommit(|conn| {
                conn.execute_batch(
                    "CREATE VIRTUAL TABLE vec_provenance_batch USING vec0(\
                subject_id TEXT PRIMARY KEY, namespace TEXT NOT NULL, kind TEXT NOT NULL, \
                field TEXT NOT NULL, embedding_model TEXT NOT NULL, \
                embedding float[2] distance_metric=cosine)",
                )?;
                if sidecar {
                    conn.execute_batch(crate::migrations::VECTOR_PROVENANCE_DDL)?;
                }
                Ok(())
            })
            .unwrap();
        let store = SqliteVecStore::new(
            Arc::clone(&pool),
            true,
            MODEL.into(),
            MODEL.into(),
            2,
            NAMESPACE.into(),
        )
        .unwrap();
        Self {
            pool,
            store,
            _directory: directory,
        }
    }

    fn seed(&self, sidecar: bool, last: u128) {
        self.pool.writer().unwrap().autocommit(|conn| {
            let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
            for number in 1..=last {
                if number.is_multiple_of(5) { continue; }
                let id = Uuid::from_u128(number).to_string();
                let namespace = if number == 7 { "ns:other" } else { NAMESPACE };
                let model = if number == 8 { "other-model-tag" } else { MODEL };
                let original = encode_f32_native(&[0.1_f32, 0.2]);
                let live = if number % 5 == 4 { encode_f32_native(&[0.2_f32, 0.1]) } else { original.clone() };
                conn.execute("INSERT INTO vec_provenance_batch(subject_id,namespace,kind,field,embedding_model,embedding) VALUES(?1,?2,'note','note.content',?3,?4)",rusqlite::params![id,namespace,model,live])?;
                if sidecar {
                    let fingerprint = match number % 5 {
                        1 => Some(VectorRecord::fingerprint_text("current text").to_string()),
                        2 => Some(VectorRecord::fingerprint_text("old text").to_string()),
                        _ => None,
                    };
                    conn.execute("INSERT INTO vector_provenance(model_key,subject_id,namespace,embedding_digest,text_fingerprint,updated_at) VALUES(?1,?2,?3,?4,?5,'2026-01-01T00:00:00Z')",rusqlite::params![MODEL,id,namespace,blake3::hash(&original).to_hex().to_string(),fingerprint])?;
                }
            }
            tx.commit()?;
            Ok(())
        }).unwrap();
    }

    fn checkouts(&self) -> u64 {
        self.pool
            .reader_acquisition_snapshot()
            .completed_pooled_checkouts
    }
}

#[tokio::test]
async fn batch_matches_point_provenance_with_one_reader_across_duplicate_boundaries() {
    let f = Fixture::new(true);
    f.seed(true, 805);
    let mut ids: Vec<_> = (1..=805).map(Uuid::from_u128).collect();
    ids.insert(398, Uuid::from_u128(1));
    ids.insert(400, Uuid::from_u128(1));
    ids.push(Uuid::from_u128(802));
    let before = f.checkouts();
    let batch = f.store.provenance_batch(&ids).await.unwrap();
    assert_eq!(
        f.checkouts() - before,
        1,
        "one admitted reader for the complete ID group"
    );
    let before = f.checkouts();
    let mut point = HashMap::new();
    let unique: HashSet<_> = ids.iter().copied().collect();
    for id in &unique {
        if let Some(value) = f.store.provenance(*id).await.unwrap() {
            point.insert(*id, value);
        }
    }
    assert_eq!(
        f.checkouts() - before,
        805,
        "counter proves the old loop's cost"
    );
    assert_eq!(batch, point);
    assert_eq!(
        batch.len(),
        643,
        "644 stored IDs minus the one foreign namespace"
    );
    assert!(
        !batch.contains_key(&Uuid::from_u128(5)),
        "missing differs from unknown"
    );
    assert!(
        !batch.contains_key(&Uuid::from_u128(7)),
        "handle namespace is not widened"
    );
    assert_eq!(
        batch[&Uuid::from_u128(1)].text_fingerprint,
        Some(VectorRecord::fingerprint_text("current text"))
    );
    assert_eq!(
        batch[&Uuid::from_u128(2)].text_fingerprint,
        Some(VectorRecord::fingerprint_text("old text"))
    );
    assert_eq!(batch[&Uuid::from_u128(3)].text_fingerprint, None);
    assert!(batch[&Uuid::from_u128(3)].updated_at.is_some());
    assert_eq!(batch[&Uuid::from_u128(4)].text_fingerprint, None);
    assert_eq!(
        batch[&Uuid::from_u128(4)].updated_at,
        None,
        "mismatched digest loses both optional fields"
    );
    assert_eq!(
        batch[&Uuid::from_u128(8)].embedding_model,
        "other-model-tag",
        "preserve stored model evidence exactly as the point read does"
    );
}

#[tokio::test]
async fn batch_preserves_legacy_unknown_rows_without_creating_a_sidecar() {
    let f = Fixture::new(false);
    f.seed(false, 5);
    let ids: Vec<_> = (1..=5).map(Uuid::from_u128).collect();
    let before = f.checkouts();
    let batch = f.store.provenance_batch(&ids).await.unwrap();
    assert_eq!(f.checkouts() - before, 1);
    assert_eq!(batch.len(), 4);
    for id in &ids[..4] {
        assert_eq!(
            Some(batch[id].clone()),
            f.store.provenance(*id).await.unwrap()
        );
        assert_eq!(batch[id].text_fingerprint, None);
        assert_eq!(batch[id].updated_at, None);
    }
    assert!(!f
        .pool
        .reader()
        .unwrap()
        .conn()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='vector_provenance')",
            [],
            |row| row.get::<_, bool>(0)
        )
        .unwrap());
    let before = f.checkouts();
    assert!(f.store.provenance_batch(&[]).await.unwrap().is_empty());
    assert_eq!(
        f.checkouts(),
        before,
        "empty input needs no reader or probe"
    );
}

#[tokio::test]
async fn corrupt_provenance_is_a_hard_error_and_releases_the_batch_reader() {
    let f = Fixture::new(true);
    f.seed(true, 3);
    f.pool
        .writer()
        .unwrap()
        .autocommit(|conn| {
            conn.execute(
                "UPDATE vector_provenance SET updated_at='not-a-timestamp' WHERE subject_id=?1",
                [Uuid::from_u128(2).to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        f.store.provenance(Uuid::from_u128(2)).await,
        Err(StorageError::Driver { .. })
    ));
    let before = f.checkouts();
    assert!(
        matches!(f.store.provenance_batch(&[Uuid::from_u128(1),Uuid::from_u128(2),Uuid::from_u128(3)]).await,
        Err(StorageError::Driver{capability:StorageCapability::Vectors,operation,..}) if operation=="vec_provenance_batch")
    );
    assert_eq!(f.checkouts() - before, 1);
    assert_eq!(
        f.pool.reader_acquisition_snapshot().active_pooled_checkouts,
        0
    );
    assert!(f
        .store
        .provenance(Uuid::from_u128(1))
        .await
        .unwrap()
        .is_some());
}
