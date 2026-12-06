# Coordinated entity reranking

`search(kind="entity", query="…", rerank=true)` reranks the fused candidate set
before the final rank floor and result limit. The default remains false.
Creation-time filters and explicit recent-first ordering retain their behavior;
reranked scores break timestamp ties. The KG search declaration and single-runtime
path share the same scorer.

The coordinator requires the same default engine identity and dimensions on
every entity-serving backend. It refuses incompatible spaces, including a backend
without a configured engine, rather than comparing unrelated cosines. Note-only
backends do not impose this requirement. Each candidate is scored at its owning
backend, with the caller's existing namespace visibility. Vector scoring reads
only the primary namespace partition: candidates visible through extra namespaces
keep their incoming score and evidence when their vectors lie outside that
partition. Other missing vectors also retain the incoming fused score. Embedding
and storage errors propagate. Backend
participation diagnostics still describe candidate retrieval rather than a second
retrieval pass.

Omitting `rerank` or passing false retains ordinary fusion and does not invoke
this stage. A topology without embeddings can continue ordinary lexical search.
