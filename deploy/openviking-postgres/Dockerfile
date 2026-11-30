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

FROM ghcr.io/volcengine/openviking@sha256:121dc552743bb4cdf1db9782b9662dd0ef2cea128362f0d1a4b3e19ad9e07b38

# The venv has no pip (it was built by uv), so install through the system pip into
# the venv's site-packages. `--no-cache-dir` keeps the layer from carrying wheels
# the runtime never reads.
RUN /usr/local/bin/pip3 install --no-cache-dir --target /app/.venv/lib/python3.13/site-packages "psycopg[binary]>=3.1"

# Fail the BUILD, not the boot, if the driver does not import: a Dockerfile that
# succeeds and a container that crash-loops is the failure this line prevents.
RUN /app/.venv/bin/python3 -c "import psycopg; print('psycopg', psycopg.__version__)"

# The schema this store requires but never creates. Copied in so the provisioning
# step has a stable path inside the image; scripts/provision-openviking-store.ps1
# applies it. It is NOT run at startup - the file's own header says a migration
# role runs it once, and doing it in an entrypoint would race two replicas.
COPY init.sql /opt/openviking-postgres/init.sql
