use std::collections::HashSet;

use chrono::{TimeZone, Utc};
use khive_db::StorageBackend;
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_storage::{
    SubstrateKind, TextDocument, TextFilter, TextQueryMode, TextSearch, TextSearchFactory,
    TextSearchRequest,
};
use uuid::Uuid;

use super::{drop_schema, fresh_schema, live_url};

const NAMESPACE: &str = "ranking_corpus";

struct CorpusEntry {
    label: &'static str,
    id: u128,
    kind: SubstrateKind,
    record_kind: &'static str,
    title: &'static str,
    body: &'static str,
}

struct BenchmarkQuery {
    label: &'static str,
    query: &'static str,
    mode: TextQueryMode,
    record_kind: Option<&'static str>,
}

fn doc_uuid(index: u128) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 | index)
}

const CORPUS: &[CorpusEntry] = &[
    CorpusEntry {
        label: "D01",
        id: 1,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "Transaction-Mode Connection Pooler",
        body: "A transaction mode pooler multiplexes stateless client connections across a smaller Postgres backend pool, returning each connection after every transaction commits.",
    },
    CorpusEntry {
        label: "D02",
        id: 2,
        kind: SubstrateKind::Note,
        record_kind: "decision",
        title: "Stateless Postgres Connections",
        body: "Every Postgres connection opens through the connection pooler with unnamed statements inside one transaction; no session advisory lock or LISTEN state may outlive a request.",
    },
    CorpusEntry {
        label: "D03",
        id: 3,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Pooler Timeout Notes",
        body: "Observed transient timeout when the pooler ran out of backend connections during a spike of long read transactions on the Postgres primary.",
    },
    CorpusEntry {
        label: "D04",
        id: 4,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "Read Committed Transaction Isolation",
        body: "Read committed transaction isolation guarantees each statement sees a snapshot of committed rows without dirty reads, pairing with optimistic preimage checks for concurrent writers.",
    },
    CorpusEntry {
        label: "D05",
        id: 5,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Concurrent Writer Isolation",
        body: "Under concurrent writers, transaction isolation alone does not serialize key claims; unique partial indexes and row locks enforce the invariant.",
    },
    CorpusEntry {
        label: "D06",
        id: 6,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "Schema Isolation Boundary",
        body: "Two graphs live in separate Postgres schemas under distinct role grants instead of row-level security, keeping private work isolated from the shared knowledge graph.",
    },
    CorpusEntry {
        label: "D07",
        id: 7,
        kind: SubstrateKind::Note,
        record_kind: "decision",
        title: "Schema Qualification Rule",
        body: "Every table, index, sequence, and trigger uses explicit schema qualification with a validated SQL identifier so the backend never mutates search_path.",
    },
    CorpusEntry {
        label: "D08",
        id: 8,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Qualified Names in DDL",
        body: "A schema test verifies every migration renders qualified table names and leaves no placeholder token before the statement runs.",
    },
    CorpusEntry {
        label: "D09",
        id: 9,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "Forward-Only Schema Migrations",
        body: "Migrations run forward-only and idempotently inside a transaction guarded by a transaction-scoped advisory lock, recording checksums in the schema ledger.",
    },
    CorpusEntry {
        label: "D10",
        id: 10,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Concurrent Migration Runner",
        body: "When two cold instances start simultaneously, the first runner migrates the schema while the second waits on the advisory lock and then skips already applied steps.",
    },
    CorpusEntry {
        label: "D11",
        id: 11,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Read-Only Store Startup",
        body: "Opening a store read-only runs no migration DDL, checks applied ledger versions with read-only queries, and refuses every write before reaching Postgres.",
    },
    CorpusEntry {
        label: "D12",
        id: 12,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "WAL Checkpoint Maintenance",
        body: "SQLite maintenance pins WAL files and executes PRAGMA wal_checkpoint(TRUNCATE) on a timer; Postgres refuses these file-specific operations by name.",
    },
    CorpusEntry {
        label: "D13",
        id: 13,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "Vacuum Capacity Guard",
        body: "Before running VACUUM on a SQLite database file, the maintenance guard estimates free disk capacity and refuses when the volume headroom is too small.",
    },
    CorpusEntry {
        label: "D14",
        id: 14,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "WAL Growth Diagnostics",
        body: "A long-lived reader transaction blocks WAL checkpoint reclamation and inflates the write-ahead log until the stale snapshot closes.",
    },
    CorpusEntry {
        label: "D15",
        id: 15,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "khive-pack-memory",
        body: "The khive-pack-memory crate implements salience-weighted and decay-weighted episodic recall over notes and supersede edges.",
    },
    CorpusEntry {
        label: "D16",
        id: 16,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Memory Pack Recall Tuning",
        body: "Benchmarking khive-pack-memory recall latency showed FTS candidate gathering dominated end-to-end query time on large namespaces.",
    },
    CorpusEntry {
        label: "D17",
        id: 17,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Pack Dependency Audit",
        body: "Memory recall depends on khive-storage traits rather than SQLite internals so the pack can run unchanged on the Postgres backend.",
    },
    CorpusEntry {
        label: "D18",
        id: 18,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "Immutable Procedure Version",
        body: "An immutable procedure version is stored in operation_definitions keyed by namespace, definition id, and version with triggers refusing any update or delete.",
    },
    CorpusEntry {
        label: "D19",
        id: 19,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "Procedure Replay Audit",
        body: "Every computed answer records the procedure definition id, version number, and content digest so a replay years later fetches the exact immutable bytes.",
    },
    CorpusEntry {
        label: "D20",
        id: 20,
        kind: SubstrateKind::Note,
        record_kind: "decision",
        title: "Version Chain Lineage",
        body: "Approving a new procedure revision inserts a fresh version row linked to its predecessor rather than mutating the earlier version in place.",
    },
    CorpusEntry {
        label: "D21",
        id: 21,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "KV Cache Quantization",
        body: "Compressing the KV cache to 4-bit blocks reduces attention memory bandwidth during long-context inference with minimal perplexity drift.",
    },
    CorpusEntry {
        label: "D22",
        id: 22,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Paged KV Attention Notes",
        body: "Grouped-query attention shrinks the KV cache footprint per token and lets batch serving fit more concurrent decode streams in GPU memory.",
    },
    CorpusEntry {
        label: "D23",
        id: 23,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Disk Cache Eviction",
        body: "Local file cache eviction drops cold embedding artifacts when workspace disk usage crosses the configured watermark.",
    },
    CorpusEntry {
        label: "D24",
        id: 24,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "Hybrid Vector Search",
        body: "Hybrid search fuses ranked hits from full-text search and dense vector search using reciprocal rank fusion before returning top results.",
    },
    CorpusEntry {
        label: "D25",
        id: 25,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "Postgres pgvector Index",
        body: "Vector search on Postgres stores embeddings in pgvector columns with HNSW indexes and applies the same namespace visibility filters as SQLite.",
    },
    CorpusEntry {
        label: "D26",
        id: 26,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Vector Search Latency Budget",
        body: "Measured cold vector search and two-hop context traversal on 500,000 entities staying well under one second through the transaction pooler.",
    },
    CorpusEntry {
        label: "D27",
        id: 27,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Interconnect Bandwidth Measurement",
        body: "NVLink interconnect sustained 900 GB/s bidirectional transfer rates across eight accelerators during tensor-parallel all-reduce.",
    },
    CorpusEntry {
        label: "D28",
        id: 28,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Storage Throughput Baseline",
        body: "Sequential NVMe reads reached 6.8 GB/s while unindexed scan workloads peaked at 900 MB/s on the test host.",
    },
    CorpusEntry {
        label: "D29",
        id: 29,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Alias Spelling Regression Note",
        body: "A slash query for 900 GB/s must not match legacy merged spellings like 900 GBs in unrelated capacity tables.",
    },
    CorpusEntry {
        label: "D30",
        id: 30,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "Canonical NDJSON Backup and Restore",
        body: "Exporting a SQLite graph to canonical NDJSON and importing into Postgres preserves ids, edges, versions, events, and timestamps for backup and restore.",
    },
    CorpusEntry {
        label: "D31",
        id: 31,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "Point-in-Time Snapshot Recovery",
        body: "Managed Postgres provides continuous WAL archiving and point-in-time snapshot recovery to restore a schema before an accidental drop.",
    },
    CorpusEntry {
        label: "D32",
        id: 32,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Soft Delete Restore Semantics",
        body: "Restoring a soft-deleted entity reclaims its released keys in one transaction and fails atomically if another live entity already holds a conflicting key.",
    },
];

const QUERIES: &[BenchmarkQuery] = &[
    BenchmarkQuery {
        label: "Q01",
        query: "postgres connection pooler",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q02",
        query: "transaction isolation",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q03",
        query: "transaction mode pooler",
        mode: TextQueryMode::Phrase,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q04",
        query: "checkpoint vacuum wal",
        mode: TextQueryMode::AnyTerm,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q05",
        query: "running migrations",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q06",
        query: "schema qualification",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q07",
        query: "khive-pack-memory",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q08",
        query: "immutable procedure version",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q09",
        query: "KV cache",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q10",
        query: "vector search",
        mode: TextQueryMode::Plain,
        record_kind: Some("definition"),
    },
    BenchmarkQuery {
        label: "Q11",
        query: "900 GB/s",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q12",
        query: "snapshot backup restore",
        mode: TextQueryMode::AnyTerm,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q13",
        query: "postgres",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q14",
        query: "transaction",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "Q15",
        query: "schema",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
];

fn corpus_documents() -> Vec<TextDocument> {
    let base_ts = 1_700_000_000_000_000i64;
    CORPUS
        .iter()
        .map(|entry| TextDocument {
            subject_id: doc_uuid(entry.id),
            kind: entry.kind,
            record_kind: Some(entry.record_kind.to_owned()),
            namespace: NAMESPACE.to_owned(),
            title: Some(entry.title.to_owned()),
            body: entry.body.to_owned(),
            tags: Vec::new(),
            metadata: None,
            updated_at: Utc.timestamp_micros(base_ts + entry.id as i64).unwrap(),
        })
        .collect()
}

fn label_for(id: Uuid) -> &'static str {
    CORPUS
        .iter()
        .find(|entry| doc_uuid(entry.id) == id)
        .map(|entry| entry.label)
        .expect("returned id must belong to the fixed corpus")
}

fn overlap_count(a: &[&str], b: &[&str]) -> usize {
    let set_a: HashSet<&str> = a.iter().copied().collect();
    b.iter().filter(|id| set_a.contains(**id)).count()
}

fn jaccard(a: &[&str], b: &[&str]) -> f64 {
    let set_a: HashSet<&str> = a.iter().copied().collect();
    let set_b: HashSet<&str> = b.iter().copied().collect();
    let union = set_a.union(&set_b).count();
    if union == 0 {
        1.0
    } else {
        set_a.intersection(&set_b).count() as f64 / union as f64
    }
}

fn sets_equal(a: &[&str], b: &[&str]) -> bool {
    let set_a: HashSet<&str> = a.iter().copied().collect();
    let set_b: HashSet<&str> = b.iter().copied().collect();
    set_a == set_b
}

#[tokio::test]
async fn ranking_comparison_corpus_against_sqlite() {
    let Some(url) = live_url() else { return };
    assert!(CORPUS.len() >= 30, "corpus must hold at least 30 documents");
    assert!(
        QUERIES.len() >= 10,
        "benchmark must define at least 10 queries"
    );

    let schema = fresh_schema("text_rank");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres");
    let pg = PostgresStores::new(writer);
    crate::common::take_test_claim(&pg, "text-ranking-1", "holder").await;

    let sqlite_backend = StorageBackend::memory().expect("open in-memory sqlite");
    let sqlite_trigram = TextSearchFactory::open(&sqlite_backend, "ranking_trigram", "trigram")
        .expect("open sqlite trigram text search");
    let sqlite_unicode61 =
        TextSearchFactory::open(&sqlite_backend, "ranking_unicode61", "unicode61")
            .expect("open sqlite unicode61 text search");

    let docs = corpus_documents();
    let pg_summary = pg.upsert_documents(docs.clone()).await.expect("pg seed");
    assert_eq!(pg_summary.affected, CORPUS.len() as u64);
    assert_eq!(pg_summary.failed, 0);

    let tri_summary = sqlite_trigram
        .upsert_documents(docs.clone())
        .await
        .expect("sqlite trigram seed");
    assert_eq!(tri_summary.affected, CORPUS.len() as u64);

    let uni_summary = sqlite_unicode61
        .upsert_documents(docs)
        .await
        .expect("sqlite unicode61 seed");
    assert_eq!(uni_summary.affected, CORPUS.len() as u64);

    let mut total_pg_hits = 0usize;
    let mut total_tri_hits = 0usize;
    let mut total_uni_hits = 0usize;
    let mut total_trigram_overlap = 0usize;
    let mut total_unicode61_overlap = 0usize;
    let mut exact_order_tri = 0usize;
    let mut exact_order_uni = 0usize;
    let mut top1_trigram_matches = 0usize;
    let mut top1_unicode61_matches = 0usize;
    let mut jaccard_tri_sum = 0.0f64;
    let mut broad_tri_overlap = 0usize;
    let mut broad_slots = 0usize;

    let first_entry = CORPUS.first().unwrap();
    let last_entry = CORPUS.last().unwrap();
    eprintln!(
        "RANK_CORPUS|docs={}|first={} (id={} uuid={})|last={} (id={} uuid={})",
        CORPUS.len(),
        first_entry.label,
        first_entry.id,
        doc_uuid(first_entry.id),
        last_entry.label,
        last_entry.id,
        doc_uuid(last_entry.id),
    );

    for q in QUERIES {
        let mut filter = TextFilter {
            namespaces: vec![NAMESPACE.to_owned()],
            ..TextFilter::default()
        };
        if let Some(rk) = q.record_kind {
            filter.record_kinds.push(rk.to_owned());
        }
        let req = TextSearchRequest {
            query: q.query.to_owned(),
            mode: q.mode.clone(),
            filter: Some(filter),
            top_k: 5,
            snippet_chars: 0,
        };

        let pg_hits = pg.search(req.clone()).await.expect("pg search");
        let tri_hits = sqlite_trigram
            .search(req.clone())
            .await
            .expect("sqlite trigram search");
        let uni_hits = sqlite_unicode61
            .search(req)
            .await
            .expect("sqlite unicode61 search");

        // Validate basic result-shape invariants on Postgres.
        assert!(pg_hits.len() <= 5);
        for (i, hit) in pg_hits.iter().enumerate() {
            assert_eq!(hit.rank, i as u32 + 1);
            assert!(hit.score.to_f64() > 0.0 && hit.score.to_f64() <= 1.0);
            if i > 0 {
                assert!(pg_hits[i - 1].score >= hit.score);
            }
            if let Some(rk) = q.record_kind {
                let entry = CORPUS
                    .iter()
                    .find(|e| doc_uuid(e.id) == hit.subject_id)
                    .unwrap();
                assert_eq!(entry.record_kind, rk);
            }
        }

        let pg_labels: Vec<&str> = pg_hits.iter().map(|h| label_for(h.subject_id)).collect();
        let tri_labels: Vec<&str> = tri_hits.iter().map(|h| label_for(h.subject_id)).collect();
        let uni_labels: Vec<&str> = uni_hits.iter().map(|h| label_for(h.subject_id)).collect();

        assert!(
            !pg_labels.is_empty(),
            "query {} ({:?}) should return at least one Postgres hit",
            q.label,
            q.query
        );

        let ov_tri = overlap_count(&pg_labels, &tri_labels);
        let ov_uni = overlap_count(&pg_labels, &uni_labels);
        total_pg_hits += pg_labels.len();
        total_tri_hits += tri_labels.len();
        total_uni_hits += uni_labels.len();
        total_trigram_overlap += ov_tri;
        total_unicode61_overlap += ov_uni;
        jaccard_tri_sum += jaccard(&pg_labels, &tri_labels);
        if pg_labels == tri_labels {
            exact_order_tri += 1;
        }
        if pg_labels == uni_labels {
            exact_order_uni += 1;
        }
        if pg_labels.first() == tri_labels.first() && !pg_labels.is_empty() {
            top1_trigram_matches += 1;
        }
        if pg_labels.first() == uni_labels.first() && !pg_labels.is_empty() {
            top1_unicode61_matches += 1;
        }
        if pg_labels.len() == 5 && tri_labels.len() == 5 {
            broad_tri_overlap += ov_tri;
            broad_slots += 5;
        }

        eprintln!(
            "RANK_ROW|{}|{:?}|{}|{}|pg={}|tri={}|ov_tri={}/5|uni={}|ov_uni={}/5",
            q.label,
            q.mode,
            q.record_kind.unwrap_or("-"),
            q.query,
            pg_labels.join(","),
            tri_labels.join(","),
            ov_tri,
            uni_labels.join(","),
            ov_uni
        );
    }
    eprintln!(
        "RANK_SUMMARY|queries={}|pg_hits={}|tri_hits={}|uni_hits={}|total_ov_tri={}|exact_order_tri={}|top1_tri={}|mean_jaccard_tri={:.2}|broad_tri={}/{}|total_ov_uni={}|exact_order_uni={}|top1_uni={}",
        QUERIES.len(),
        total_pg_hits,
        total_tri_hits,
        total_uni_hits,
        total_trigram_overlap,
        exact_order_tri,
        top1_trigram_matches,
        jaccard_tri_sum / QUERIES.len() as f64,
        broad_tri_overlap,
        broad_slots,
        total_unicode61_overlap,
        exact_order_uni,
        top1_unicode61_matches
    );

    drop(pg);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

const CJK_NAMESPACE: &str = "cjk_ranking_corpus";

fn cjk_doc_uuid(index: u128) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0100 | index)
}

const CJK_CORPUS: &[CorpusEntry] = &[
    CorpusEntry {
        label: "C01",
        id: 1,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "中国北京城市规划",
        body: "中国北京城市规划方案涵盖轨道交通与基础设施长期布局，强调高密度片区的空间治理。",
    },
    CorpusEntry {
        label: "C02",
        id: 2,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "区域基础设施方案",
        body: "针对华北地区中国北京城市建设中的交通拥堵问题，提交了分阶段改造方案与数据评估。",
    },
    CorpusEntry {
        label: "C03",
        id: 3,
        kind: SubstrateKind::Note,
        record_kind: "decision",
        title: "北京Rust开发规范",
        body: "北京Rust开发团队约定所有数据库查询必须在单一事务内完成并兼容连接池模式。",
    },
    CorpusEntry {
        label: "C04",
        id: 4,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "全文检索索引维护",
        body: "中文全文检索需要对连续汉字串建立二元语法索引，确保两字词在长句中稳定命中。",
    },
    CorpusEntry {
        label: "C05",
        id: 5,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "跨城市交通对比",
        body: "对比上海与南京的轨道交通方案，并分析北京早高峰客流分布与换乘效率。",
    },
    CorpusEntry {
        label: "C06",
        id: 6,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Postgres事务隔离记录",
        body: "在高并发写入场景下测试Postgres事务隔离级别与连接池超时表现，整理调优方案。",
    },
    CorpusEntry {
        label: "C07",
        id: 7,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "東京タワー全文検索",
        body: "東京タワー周辺の案内データを対象に日本語の全文検索エンジンを構築する設計書。",
    },
    CorpusEntry {
        label: "C08",
        id: 8,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "東京とPostgresの連携",
        body: "東京とPostgresの連携環境でトランザクションモードプーラーを経由した検索性能を計測した。",
    },
    CorpusEntry {
        label: "C09",
        id: 9,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "Postgres運用記録",
        body: "東京のサーバーでPostgresを運用し、夜間バッチによる全文検索インデックス更新を確認した。",
    },
    CorpusEntry {
        label: "C10",
        id: 10,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "KVキャッシュ量子化",
        body: "長文推論におけるKVキャッシュの量子化手法と検索遅延への影響を比較したメモ。",
    },
    CorpusEntry {
        label: "C11",
        id: 11,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "電波塔の保守記録",
        body: "東京タワーの通信設備点検と電源冗長化に関する定期報告書をまとめた。",
    },
    CorpusEntry {
        label: "C12",
        id: 12,
        kind: SubstrateKind::Note,
        record_kind: "decision",
        title: "日本語形態素とNグラム",
        body: "拡張機能に依存せずNグラム索引で日本語全文検索を実現する方針を決定した。",
    },
    CorpusEntry {
        label: "C13",
        id: 13,
        kind: SubstrateKind::Entity,
        record_kind: "definition",
        title: "한국어 검색 엔진",
        body: "한국어 검색 엔진은 조사 결합 형태에서도 핵심 명사를 정확히 찾을 수 있어야 합니다.",
    },
    CorpusEntry {
        label: "C14",
        id: 14,
        kind: SubstrateKind::Note,
        record_kind: "procedure",
        title: "데이터베이스 색인 설계",
        body: "데이터베이스에서전문검색엔진을운영할때GIN인덱스성능과메모리사용량을점검합니다.",
    },
    CorpusEntry {
        label: "C15",
        id: 15,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "한국어SQLite테스트",
        body: "한국어 전문 검색 엔진 비교를 위해 SQLite와 Postgres의 데이터베이스의 응답 순위를 기록했다.",
    },
    CorpusEntry {
        label: "C16",
        id: 16,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "트랜잭션 풀러 점검",
        body: "연결 풀러를 경유하는 데이터베이스에서 장시간 읽기 트랜잭션의 지연 원인을 분석했다.",
    },
    CorpusEntry {
        label: "C17",
        id: 17,
        kind: SubstrateKind::Note,
        record_kind: "observation",
        title: "서울 도시 계획 노트",
        body: "서울특별시 대중교통 노선 개편과 실시간 검색 서비스 연동 방안을 정리했다.",
    },
    CorpusEntry {
        label: "C18",
        id: 18,
        kind: SubstrateKind::Note,
        record_kind: "decision",
        title: "다국어 검색 정책",
        body: "중국어 일본어 한국어 및 영문 혼합 문서에서 일관된 검색 경험을 제공하는 원칙을 세웠다.",
    },
];

const CJK_QUERIES: &[BenchmarkQuery] = &[
    BenchmarkQuery {
        label: "CQ01",
        query: "北京",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ02",
        query: "城市规划",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ03",
        query: "北京 方案",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ04",
        query: "北京 城市",
        mode: TextQueryMode::Phrase,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ05",
        query: "検索",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ06",
        query: "タワー",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ07",
        query: "全文検索",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ08",
        query: "데이터베이스",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ09",
        query: "한국어 검색 엔진",
        mode: TextQueryMode::Phrase,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ10",
        query: "東京 Postgres",
        mode: TextQueryMode::Plain,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ11",
        query: "東京とPostgres",
        mode: TextQueryMode::Phrase,
        record_kind: None,
    },
    BenchmarkQuery {
        label: "CQ12",
        query: "北京 タワー 검색",
        mode: TextQueryMode::AnyTerm,
        record_kind: None,
    },
];

fn cjk_corpus_documents() -> Vec<TextDocument> {
    let base_ts = 1_700_000_000_000_000i64;
    CJK_CORPUS
        .iter()
        .map(|entry| TextDocument {
            subject_id: cjk_doc_uuid(entry.id),
            kind: entry.kind,
            record_kind: Some(entry.record_kind.to_owned()),
            namespace: CJK_NAMESPACE.to_owned(),
            title: Some(entry.title.to_owned()),
            body: entry.body.to_owned(),
            tags: Vec::new(),
            metadata: None,
            updated_at: Utc.timestamp_micros(base_ts + entry.id as i64).unwrap(),
        })
        .collect()
}

fn cjk_label_for(id: Uuid) -> &'static str {
    CJK_CORPUS
        .iter()
        .find(|entry| cjk_doc_uuid(entry.id) == id)
        .map(|entry| entry.label)
        .expect("returned id must belong to the fixed CJK corpus")
}

#[tokio::test]
async fn cjk_ranking_comparison_corpus_against_sqlite() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_cjk_rank");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres");
    let pg = PostgresStores::new(writer);
    crate::common::take_test_claim(&pg, "text-ranking-2", "holder").await;

    let sqlite_backend = StorageBackend::memory().expect("open in-memory sqlite");
    let sqlite_trigram = TextSearchFactory::open(&sqlite_backend, "cjk_trigram", "trigram")
        .expect("open sqlite trigram text search");
    let sqlite_unicode61 = TextSearchFactory::open(&sqlite_backend, "cjk_unicode61", "unicode61")
        .expect("open sqlite unicode61 text search");

    let docs = cjk_corpus_documents();
    let pg_summary = pg
        .upsert_documents(docs.clone())
        .await
        .expect("pg cjk seed");
    assert_eq!(pg_summary.affected, CJK_CORPUS.len() as u64);
    assert_eq!(pg_summary.failed, 0);

    let tri_summary = sqlite_trigram
        .upsert_documents(docs.clone())
        .await
        .expect("sqlite trigram cjk seed");
    assert_eq!(tri_summary.affected, CJK_CORPUS.len() as u64);

    let uni_summary = sqlite_unicode61
        .upsert_documents(docs)
        .await
        .expect("sqlite unicode61 cjk seed");
    assert_eq!(uni_summary.affected, CJK_CORPUS.len() as u64);

    let mut total_pg_hits = 0usize;
    let mut total_tri_hits = 0usize;
    let mut total_uni_hits = 0usize;
    let mut total_trigram_overlap = 0usize;
    let mut total_unicode61_overlap = 0usize;
    let mut exact_set_tri = 0usize;
    let mut exact_order_tri = 0usize;
    let mut top1_trigram_matches = 0usize;
    let mut uni_empty_queries = 0usize;

    let first_cjk = CJK_CORPUS.first().unwrap();
    let last_cjk = CJK_CORPUS.last().unwrap();
    eprintln!(
        "CJK_RANK_CORPUS|docs={}|first={} (id={} uuid={})|last={} (id={} uuid={})",
        CJK_CORPUS.len(),
        first_cjk.label,
        first_cjk.id,
        cjk_doc_uuid(first_cjk.id),
        last_cjk.label,
        last_cjk.id,
        cjk_doc_uuid(last_cjk.id),
    );

    for q in CJK_QUERIES {
        let filter = TextFilter {
            namespaces: vec![CJK_NAMESPACE.to_owned()],
            ..TextFilter::default()
        };
        let req = TextSearchRequest {
            query: q.query.to_owned(),
            mode: q.mode.clone(),
            filter: Some(filter),
            top_k: 5,
            snippet_chars: 0,
        };

        let pg_hits = pg.search(req.clone()).await.expect("pg cjk search");
        let tri_hits = sqlite_trigram
            .search(req.clone())
            .await
            .expect("sqlite trigram cjk search");
        let uni_hits = sqlite_unicode61
            .search(req)
            .await
            .expect("sqlite unicode61 cjk search");

        assert!(pg_hits.len() <= 5);
        for (i, hit) in pg_hits.iter().enumerate() {
            assert_eq!(hit.rank, i as u32 + 1);
            assert!(hit.score.to_f64() > 0.0 && hit.score.to_f64() <= 1.0);
            if i > 0 {
                assert!(pg_hits[i - 1].score >= hit.score);
            }
        }

        let pg_labels: Vec<&str> = pg_hits
            .iter()
            .map(|h| cjk_label_for(h.subject_id))
            .collect();
        let tri_labels: Vec<&str> = tri_hits
            .iter()
            .map(|h| cjk_label_for(h.subject_id))
            .collect();
        let uni_labels: Vec<&str> = uni_hits
            .iter()
            .map(|h| cjk_label_for(h.subject_id))
            .collect();

        assert!(
            !pg_labels.is_empty(),
            "CJK query {} ({:?}) should return at least one Postgres hit",
            q.label,
            q.query
        );

        let ov_tri = overlap_count(&pg_labels, &tri_labels);
        let ov_uni = overlap_count(&pg_labels, &uni_labels);
        total_pg_hits += pg_labels.len();
        total_tri_hits += tri_labels.len();
        total_uni_hits += uni_labels.len();
        total_trigram_overlap += ov_tri;
        total_unicode61_overlap += ov_uni;
        if sets_equal(&pg_labels, &tri_labels) {
            exact_set_tri += 1;
        }
        if pg_labels == tri_labels {
            exact_order_tri += 1;
        }
        if pg_labels.first() == tri_labels.first() && !pg_labels.is_empty() {
            top1_trigram_matches += 1;
        }
        if uni_labels.is_empty() {
            uni_empty_queries += 1;
        }

        eprintln!(
            "CJK_RANK_ROW|{}|{:?}|{}|pg={}|tri={}|ov_tri={}/5|uni={}|ov_uni={}/5",
            q.label,
            q.mode,
            q.query,
            pg_labels.join(","),
            tri_labels.join(","),
            ov_tri,
            uni_labels.join(","),
            ov_uni
        );
    }
    eprintln!(
        "CJK_RANK_SUMMARY|queries={}|pg_hits={}|tri_hits={}|uni_hits={}|total_ov_tri={}|exact_set_tri={}|exact_order_tri={}|top1_tri={}|total_ov_uni={}|uni_empty={}",
        CJK_QUERIES.len(),
        total_pg_hits,
        total_tri_hits,
        total_uni_hits,
        total_trigram_overlap,
        exact_set_tri,
        exact_order_tri,
        top1_trigram_matches,
        total_unicode61_overlap,
        uni_empty_queries
    );

    drop(pg);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}
