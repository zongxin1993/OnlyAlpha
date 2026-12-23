from __future__ import annotations

from contextlib import closing
import json
import select
import subprocess

from support._backend_checks import (
    OfflineProbe, RESULT_CASES, ROOT, SECOND, STOP_CASES, check_probe_container,
    check_verification_locks, file_sha256, memory_record, monitor_ns, stop_observer, time_left,
    verification_source_sha256, watch_diagnostics,
)


def run_channel(batch, files, scenario, databases):
    batch.cases.end = batch.deadline
    batch.prepare(files)
    if batch.database_identity() != databases or file_sha256(batch.source.parent / "stop-watch") != batch.image:
        raise ValueError("看护或原两库变更")
    batch.control = batch.cases.begin()
    batch.revoked = False
    batch.create()
    expected = 0 if scenario == "normal" or scenario in RESULT_CASES else 125
    with stop_observer(batch) as observer, (batch.evidence / "frames").open("x", buffering=1) as trace:
        batch.control.check()
        base, command = batch.request("start", "--attach", "--interactive", batch.cid)
        with base.with_suffix(".stderr").open("xb") as err:
            batch.check_command(("start",))
            task = subprocess.Popen(command, cwd=batch.evidence, env=batch.env, stderr=err,
                                    stdout=subprocess.PIPE, stdin=subprocess.PIPE, bufsize=0)
            try:
                batch.confirm_start(task)
                with base.with_suffix(".stderr").open("rb") as diagnostics, closing(select.kqueue()) as changes:
                    event = select.kevent(diagnostics.fileno(), filter=select.KQ_FILTER_VNODE,
                                          flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                          fflags=select.KQ_NOTE_WRITE)
                    changes.control([event], 0, 0)
                    ready = diagnostics.read(2049)
                    end = min(batch.deadline, monitor_ns() + 2 * SECOND)
                    while b"\n" not in ready and len(ready) <= 2048:
                        if task.poll() is not None or not changes.control(None, 1, time_left(end)):
                            raise ValueError("未取得看护初始采样")
                        ready += diagnostics.read(2049 - len(ready))
                    if len(ready) > 2048:
                        raise ValueError("看护就绪记录超量")
                if not ready.endswith(b"\n") or len(ready.splitlines()) != 1:
                    raise ValueError("原看护未提供就绪前采样")
                batch.diagnostic_path = base.with_suffix(".stderr")
                batch.ready = ready.decode().strip()
                batch.monitor.pressure.record(batch.cid, batch.limit, memory_record(batch.ready, "ready"))
                batch.memory()
                batch.exchange(task, scenario, observer, batch.front, trace)
            finally:
                batch.frame_end = None
                if not task.stdin.closed:
                    task.stdin.close()
                code = task.wait(timeout=min(8, time_left(batch.deadline)))
                rest = b"" if task.stdout.closed else task.stdout.read(4097)
                task.stdout.close()
                base.with_suffix(".stdout").write_bytes(rest)
                base.with_suffix(".exit").write_text(f"{monitor_ns()} {task.pid} {code}\n")
        info, = json.loads(batch.run("inspect", "--type", "container", batch.cid))
        check_probe_container(info, batch.cid, batch.name, batch.service, "exited", exit_code=expected)
        if (code != expected or rest or batch.trigger != (scenario if expected else None)
                or (batch.front.poll() is not None) != (scenario in ("frontend", "output"))):
            raise ValueError("看护或原客户端的退出或故障命中错误")
        watch_diagnostics(batch, base.with_suffix(".stderr").read_bytes(), code, task.pid, info)
    check_verification_locks()
    batch.check_budget(databases)
    if scenario != "supervisor_exit":
        if batch.run("rm", batch.cid).strip().decode() != batch.cid:
            raise ValueError("本批原对象未确认释放")
    time_left(batch.deadline)
    print("停验观察", scenario, code, batch.sample_seen, flush=True)


def run_channels(batch, files, digest, image, databases):
    with (batch.evidence / "cases").open("x") as out:
        out.write("".join(name + "\n" for name in STOP_CASES))
    for scenario in STOP_CASES:
        batch.monitor.pressure.check(work=True)
        started = monitor_ns()
        case = batch.evidence / scenario
        case.mkdir(mode=0o700)
        probe = OfflineProbe(case, digest, "channel", parent=batch.evidence, scenario=scenario)
        probe.image, probe.cases, probe.monitor = image, batch.cases, batch.monitor
        probe.deadline = started + 60 * SECOND
        run_channel(probe, files, scenario, databases)
    batch.deadline = probe.deadline
    if verification_source_sha256(batch.source) != digest or verification_source_sha256(ROOT) != digest:
        raise ValueError("停验检查期间源码变更")
