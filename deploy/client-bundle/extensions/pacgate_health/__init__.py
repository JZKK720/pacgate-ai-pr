"""Pacgate health extension.

WHY THIS EXISTS
    deer-flow 2.2.0 ships a complete extension platform (deerflow/extensions:
    loader, registry, host_access, isolation, plugin_tools) and this deployment
    loaded none, so nothing proved the platform works. A capability nobody
    exercises is indistinguishable from a capability that is broken.

    This extension is the smallest thing that proves the whole path: it is
    discovered by entry point, imported by the loader, its ``install`` is called
    exactly once, and the loader records it in its inventory.

WHAT IT DOES NOT DO
    It grants itself no host access, opens no connection, and touches no data.
    ``host_access`` stays at its default (denied) on purpose: a health check that
    needed privileges would be testing the privileges, not the platform.
"""

from __future__ import annotations

__all__ = ["install", "install_count"]

# Incremented on every install() call. The gate asserts it is exactly one: an
# extension that installs twice indicates the loader double-importing, which is
# a real defect the platform's ordering guarantees are supposed to prevent.
install_count = 0


def install(registry, config):  # noqa: ANN001 - host contract is duck-typed
    """Register this extension's contributions with the host.

    ``registry`` is the ExtensionRegistry the loader passes; ``config`` is the
    ``plugins[].config`` mapping from config.yaml, passed verbatim.
    """
    global install_count
    install_count += 1
    return True
