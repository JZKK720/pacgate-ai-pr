# OpenViking with the Postgres account-store driver.
#
# TWO THINGS ARE MISSING FROM THE PUBLISHED IMAGE, and both are required before
# `server.account_store.provider: postgres` can work. Measured 2026-11-30.
#
# 1. THE DRIVER.
#    postgres_config.py builds   postgresql+psycopg://...
#    image contains              psycopg2   (a DIFFERENT driver, not the async one)
#    image is missing            psycopg    (v3, the one that URL names)
#    Without it the ASGI runtime fails at startup and the container crash-loops.
#
# 2. THE SCHEMA.
#    The store never creates its own tables. `account_stores/sql/` ships
#    `postgres/init.sql`, headed "provisioned by a migration/administrator role.
#    Run once in the database used by account_store.params.database. ... Runtime
#    startup never creates or migrates tables." Without it the same crash-loop
#    results, so applying the driver alone is not enough.
#
# WHY NOT `docker exec pip install`
#    Because it does not survive. The driver was installed into a container and
#    worked; recreating the container discarded it and the crash-loop returned.
#    Any real deployment recreates containers, so the driver must be IN the image.
#
# PROVEN 2026-11-30: with this layer built and init.sql applied to a scratch
# database, OpenViking started healthy and wrote its default account
# (`default` / `openviking-server`) into `ov_accounts` in Postgres.
#
# WHY THE BASE IS PINNED BY DIGEST, NOT BY TAG
#    openviking is a THIRD-PARTY image; no Pacgate release publishes it. Pinning
#    the digest is what makes this layer reproducible, and re-deriving it from a
#    moving tag would silently change what the client runs.
#
# BASE: v0.5.7 (2026-12-01), digest 2acb732e8b49. Promoted from 0.5.6 on
# 2026-12-03 after a scratch-database rehearsal proved the account-store schema
# still applies cleanly and that the one new upstream migration
# (migrations/0002_account_frozen_files.sql) adds `ov_accounts.frozen_files`.
# Do NOT promote to a new digest without re-running that rehearsal against a
# throwaway database - the account store holds the only copy of client
# credentials and a bad base image crash-loops the service on next start.

FROM ghcr.io/volcengine/openviking@sha256:2acb732e8b492cafe3ff3da821655f977593b1c0cc4d48e3c5ed8eeb70693e03

# The venv is built by uv and has no pip, so install through the system pip into
# the venv's site-packages. `--no-cache-dir` keeps the layer from carrying wheels
# the runtime never reads.
#
# The interpreter path is probed rather than hardcoded (2026-12-01: assuming 3.13
# meant assuming a directory name, and a wrong one installs the driver where the
# runtime cannot import it while the build still succeeds).
RUN set -eux; \
    PYVENV="$(ls -d /app/.venv/lib/python* | head -1)/site-packages"; \
    test -d "$PYVENV" || { echo "no site-packages under /app/.venv/lib"; exit 1; }; \
    /usr/local/bin/pip3 install --no-cache-dir --target "$PYVENV" "psycopg[binary]>=3.1"; \
    echo "installed into $PYVENV"

# Fail the BUILD, not the boot, if the driver does not import: a Dockerfile that
# succeeds and a container that crash-loops is the failure this line prevents.
RUN /app/.venv/bin/python3 -c "import psycopg; print('psycopg', psycopg.__version__)"

# The schema this store requires but never creates. Copied in so the provisioning
# step has a stable path inside the image; scripts/provision-openviking-store.ps1
# applies it. It is NOT run at startup - the file's own header says a migration
# role runs it once, and doing it in an entrypoint would race two replicas.
COPY init.sql /opt/openviking-postgres/init.sql
COPY migrations/ /opt/openviking-postgres/migrations/
