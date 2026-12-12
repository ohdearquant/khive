# Sharing embedding models between stores

`KhiveRuntime::try_from_backend_with_shared_embedders(backend, config, source)`
constructs a runtime over a separate backend while sharing the source runtime's
embedding providers and lazy model instances. Both cold initialization and
already loaded services are shared. The destination's prepared embedding
configuration must match the source, including peer order, weights and widths.

The constructor retains ordinary configuration validation, persisted index
checks and model registration for the destination. It does not prepare the core
schema or complete a host's startup barriers. Vector rows, named-vector caches,
namespace scope and core-backend routing remain local to the destination.
Sharing model instances does not grant access to the source store.

For `[[projects]]`, `embed = true` enables embedding and each entry must state the
setting. A host that constructs each project with the ordinary constructor can
load an additional copy of each configured model per project. Such a host must
adopt the shared-model constructor to avoid that cost; `embed = false` keeps the
ordinary embedding-disabled construction path. The model-sharing API alone does
not change an existing host's installation path.
