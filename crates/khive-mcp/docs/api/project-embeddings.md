# Project embedding configuration

Every `[[projects]]` entry must state `embed = true` or `embed = false`; there is
no implicit default. An enabled project shares the main runtime's configured
embedding providers and model instances, including a model already loaded by
main or another enabled project. Concurrent cold use initializes one instance.

Each project's vectors and named-vector caches remain in that project's store.
Sharing a model does not expose another project's records, change namespace
visibility, or change the roles required by the project selector. An
embedding-disabled project retains its own empty model registry and lexical
search behavior.

Before this shared-model installation path is deployed, an enabled project can
load a separate copy of every configured model. Use `embed = false` where that
additional memory cost is unacceptable. Shared model weights do not eliminate
per-project SQLite, index, connection or query-result memory costs.
