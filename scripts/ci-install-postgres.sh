#!/usr/bin/env bash
# ci-install-postgres.sh: install Postgres 17, pgvector and PgBouncer on a hosted Ubuntu runner.
#
# The postgres-store job runs the Postgres store's live tests against a server and through a
# transaction-mode pooler. Both come from the PostgreSQL project's apt repository rather than a
# container image, because Docker Hub refuses anonymous pulls.
set -euo pipefail

# The chrome apt list that ci-install-ripgrep.sh disables fails `apt-get update` here too, and the
# repository script below runs it. Neither package needs anything from that list.
for f in /etc/apt/sources.list.d/google-chrome.list \
         /etc/apt/sources.list.d/google-chrome.sources; do
  if [ -e "$f" ]; then sudo mv "$f" "$f.disabled"; fi
done
# The runner image also lists Microsoft's package repository, which at times answers 403 and fails
# the same `apt-get update`. Nothing installed here comes from it, so its lists are set aside too.
for f in /etc/apt/sources.list.d/*; do
  case "$f" in *.list|*.sources) ;; *) continue ;; esac
  if grep -q 'packages\.microsoft\.com' "$f"; then sudo mv "$f" "$f.disabled"; fi
done
sudo /usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y
# pgvector: vector writes need the `vector` extension. The job creates it in the main test database
# and leaves a second database without it.
sudo apt-get install --yes --no-install-recommends postgresql-17 postgresql-17-pgvector pgbouncer
# The package starts a PgBouncer of its own on the default port; the job runs one with its settings.
sudo systemctl stop pgbouncer || true
/usr/lib/postgresql/17/bin/postgres --version
pgbouncer --version
