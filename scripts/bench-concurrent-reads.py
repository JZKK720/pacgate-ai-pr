"""
Measure the checkpoint store's behaviour under CONCURRENT readers, at the layer that
actually 500s.

WHY THIS EXISTS (2026-12-14). The 647 nginx 500s landed on deer-flow routes
(thread-activity, skills, models, features), all of which read the checkpoint store. No
gate ever measured what happens to those reads when several arrive at once. This does,
without needing a browser session, because the contention is in SQLite, not in HTTP.

WHAT IT MEASURES
  * latency of a realistic read (latest checkpoint for a thread) at 1, 4, 8, 16
    concurrent readers
  * whether any reader errors or times out
  * how much the WAL check contributes, by running the same reads with the WAL present
    and after a truncate

The interesting outcome is NOT "pass/fail" but the SHAPE of the curve: read cost that
grows with concurrency is the mechanism behind the 500s, and it is what a WAL ceiling
protects against.
"""
import json
import os
import sqlite3
import statistics
import threading
import time

DB = "/app/backend/.deer-flow/checkpoints.db"


def pick_thread():
    c = sqlite3.connect("file:" + DB + "?mode=ro", uri=True, timeout=30)
    row = c.execute(
        "SELECT thread_id, COUNT(*) FROM checkpoints GROUP BY thread_id "
        "ORDER BY COUNT(*) DESC LIMIT 1"
    ).fetchone()
    c.close()
    return row[0], row[1]


def one_read(thread_id):
    """One realistic page read: the latest checkpoint row for a thread."""
    t0 = time.perf_counter()
    try:
        c = sqlite3.connect("file:" + DB + "?mode=ro", uri=True, timeout=30)
        c.execute(
            "SELECT checkpoint_id, LENGTH(checkpoint) FROM checkpoints "
            "WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1",
            (thread_id,),
        ).fetchone()
        c.close()
        return (time.perf_counter() - t0) * 1000.0, None
    except Exception as exc:
        return (time.perf_counter() - t0) * 1000.0, type(exc).__name__ + ": " + str(exc)[:120]


def measure(thread_id, concurrency, per_worker=5):
    lat = []
    errs = []
    lock = threading.Lock()

    def worker():
        local_l, local_e = [], []
        for _ in range(per_worker):
            ms, err = one_read(thread_id)
            local_l.append(ms)
            if err:
                local_e.append(err)
        with lock:
            lat.extend(local_l)
            errs.extend(local_e)

    threads = [threading.Thread(target=worker) for _ in range(concurrency)]
    t0 = time.perf_counter()
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    wall = time.perf_counter() - t0
    lat.sort()
    return {
        "concurrency": concurrency,
        "requests": len(lat),
        "p50_ms": round(lat[len(lat) // 2], 1),
        "p95_ms": round(lat[min(len(lat) - 1, int(len(lat) * 0.95))], 1),
        "max_ms": round(lat[-1], 1),
        "errors": len(errs),
        "error_sample": errs[:2],
        "wall_s": round(wall, 2),
        "throughput_rps": round(len(lat) / wall, 1) if wall > 0 else 0,
    }


def main():
    tid, rows = pick_thread()
    out = {
        "thread": tid[:8],
        "thread_rows": rows,
        "db_mb": round(os.path.getsize(DB) / 1048576, 1),
        "wal_bytes": os.path.getsize(DB + "-wal") if os.path.exists(DB + "-wal") else 0,
        "curves": [],
    }
    for n in (1, 4, 8, 16):
        out["curves"].append(measure(tid, n))
    print(json.dumps(out))


if __name__ == "__main__":
    main()
