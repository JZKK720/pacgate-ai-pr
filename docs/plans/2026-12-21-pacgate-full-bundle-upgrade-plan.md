# Pacgate Full Bundle Upgrade Plan

## Overview

Sync the deployment branch to `origin/main`, keep every Pacgate runtime on the
latest published GHCR release, and prove the bundle from a fresh client clone
through the live document-generation round trip. Preserve the pre-existing QM
front-door fixes while correcting any installer drift they expose.

## Tasks

### Task 1: Make QM bootstrap release-coherent

**Files:**
- Modify: `deploy/client-bundle/setup-qm.ps1`
- Modify: `scripts/audit-qm-bootstrap.ps1`
- Modify: `scripts/test-qm-mutations.ps1`

**Step 1: Implement the pin resolver**

Read `LOCAL_SANDBOX_IMAGE` from the staged `compose.qm.yaml`; honor an explicit
environment override; stop when the compose default is absent or malformed. In
the same bootstrap path, repair a missing, directory-shaped, or undersized
Docker CLI on both first install and re-run with an existing `.env`.

**Step 2: Verify**

Run:

```powershell
pwsh -NoProfile -File scripts/audit-qm-bootstrap.ps1
pwsh -NoProfile -File scripts/test-qm-mutations.ps1
```

Expected: both commands exit 0, and the audit reports that `setup-qm.ps1` derives
the sandbox wrapper image from compose.

**Step 3: Commit**

```powershell
git add deploy/client-bundle/setup-qm.ps1 scripts/audit-qm-bootstrap.ps1 scripts/test-qm-mutations.ps1
git commit -m "fix(qm): derive sandbox image from compose"
```

### Task 2: Make upgraded-state database probes warning-safe

**Files:**
- Modify: `scripts/lib/PgQuery.ps1`
- Modify: `scripts/provision-openviking-store.ps1`
- Modify: `scripts/test-lane-connectivity.ps1`
- Modify: `scripts/audit-e2e-credentials.ps1`
- Modify: `scripts/test-auth-provisioning-gate.ps1`

**Step 1: Separate scalar stdout from psql diagnostics**

Keep PostgreSQL collation warnings on stderr out of scalar values. Reuse the
shared query helper for schema probes, lane checks, and probe cleanup; use a
password-scoped psql call for the credential audit.

**Step 2: Verify**

Run:

```powershell
pwsh -NoProfile -File scripts/provision-openviking-store.ps1
pwsh -NoProfile -File scripts/test-lane-connectivity.ps1
pwsh -NoProfile -File scripts/audit-e2e-credentials.ps1
pwsh -NoProfile -File scripts/test-auth-provisioning-gate.ps1
```

Expected: the existing OpenViking account-store schema is detected, its
forward migration applies idempotently, and all live scalar assertions pass
despite a collation warning on stderr.

**Step 3: Commit**

```powershell
git add scripts/lib/PgQuery.ps1 scripts/provision-openviking-store.ps1 scripts/test-lane-connectivity.ps1 scripts/audit-e2e-credentials.ps1 scripts/test-auth-provisioning-gate.ps1
git commit -m "fix(gates): ignore psql diagnostics in scalar values"
```

### Task 3: Re-stage the QM deployment

**Files:**
- Modify (generated): `deploy/client-bundle/qm-pacgate/**`

**Step 1: Refresh tracked definitions**

Run `deploy/client-bundle/setup-qm.ps1` non-interactively using the existing
machine credentials and preserve `.env`.

**Step 2: Verify**

Run:

```powershell
pwsh -NoProfile -File scripts/test-qm-currentness.ps1
```

Expected: tracked and staged definitions agree; remaining stale-state checks
identify only containers that need recreation.

### Task 4: Recreate current-release containers

**Files:**
- No tracked source changes

**Step 1: Pull and recreate the pinned stack**

Pull every image resolved by both Pacgate compose lanes and recreate the main and
QM containers without rebuilding local images.

**Step 2: Verify**

Run:

```powershell
pwsh -NoProfile -File scripts/test-stack-version-coherence.ps1
pwsh -NoProfile -File scripts/test-qm-currentness.ps1
```

Expected: every running Pacgate container matches the `0.3.27` image now named by
the pin, and QM currentness has no stale dimensions.

### Task 5: Prove the installer from a clean checkout

**Files:**
- No tracked source changes unless a gate finds a defect

**Step 1: Run install-path gates**

Run:

```powershell
pwsh -NoProfile -File scripts/test-update-end-to-end.ps1
pwsh -NoProfile -File scripts/test-install-render.ps1
pwsh -NoProfile -File scripts/check-installer-syntax.ps1
```

**Step 2: Exercise a fresh clone**

Clone the repository into a temporary directory and run the non-destructive
preflight/render installer gates there.

Expected: no dependency on machine-local credentials, generated configs, or
previously pulled images.

### Task 6: Verify the Pacgate round trip

**Files:**
- No tracked source changes unless a live gate finds a defect

**Step 1: Run the full post-deploy audit**

Run:

```powershell
pwsh -NoProfile -File scripts/audit-post-deploy.ps1 -KeepGoing
```

Expected: zero failed or blocked stages. The generative document stages must
produce and retrieve a real artifact through the full bundle.

**Step 2: Record the outcome**

Summarize the released image tag, running image IDs, clean-clone installer result,
QM state, and document round-trip verdict.
