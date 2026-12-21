from __future__ import annotations

from collections import deque

from support._backend_checks import (
    ROOT, WATCH_SOURCE, check_verification_locks, source_files, time_left,
)


def run_readiness(batch, files):
    with batch.attached_bootstrap():
        source_hash = files[WATCH_SOURCE][4:]
        checksum = ("exec", batch.cid, "/usr/bin/sha256sum", *batch.bootstrap_paths(source_hash))
        batch.reads = deque((*batch.memory_reads(), checksum, *batch.memory_reads()))
        batch.memory()
        batch.bootstrap_inputs(source_hash)
        if batch.reads or len(batch.monitor.cgroup) != 2:
            raise ValueError("内核双读或中间散列未完整执行")
    check_verification_locks()
    batch.check_budget(batch.monitor.original)
    if (batch.monitor.objects != {batch.cid} or len(batch.monitor.pairs) != 2 or batch.monitor.failed
            or batch.monitor.pressure.stopped or files != source_files(batch.source) or files != source_files(ROOT)):
        raise ValueError("就绪检查对象、来源或双库证据不完整")
    batch.check_readiness()
    first, last = batch.monitor.cgroup
    print("就绪检查内核采样（纳秒）", first, last, "间隔", last[0] - first[1],
          "双库检查", batch.monitor.pairs, flush=True)
    if batch.monitor.pressure.low:
        raise ValueError("末次 VM 低余量告警，暂不就绪")
    batch.monitor.report(batch.evidence)
    time_left(batch.deadline)
