from __future__ import annotations

from .offline import reject
from dataclasses import replace
import hashlib
import json
import stat

from support._backend_checks import (
    CARGO_REFERENCE, CargoBootstrap, CargoBudget, CargoClock, CargoClosure, CargoEvent,
    CargoExchange, CargoExitNotice, CargoFile, CargoHandle, CargoInputs, CargoIsolation,
    CargoJournal, CargoPair, CargoPartition, CargoPeer, CargoProcess, CargoRequest, CargoSample,
    CargoScope, CargoWitness, DB_NAMES, LINUX_CHECKS, LINUX_IMAGE, LINUX_TOOLCHAIN, MIB,
    MemorySample, ROOT, SECOND, cargo_capacity, cargo_ceiling, cargo_deadline, cargo_frames,
    cargo_overhead, cargo_pids, cargo_stop, cargo_streams, cargo_target, cargo_tree_exit,
    check_cargo_group, check_cargo_inputs, database_rows, verify_cargo_fault, verify_cargo_trace,
)


def check_cargo_fault_trace():
    limits = (SECOND,) * 4
    original = CargoProcess(11, 9, 11, 10, 65534, "cargo", "test", (1, 11))
    child = CargoProcess(12, 11, 11, 12, 65534, "rustc", "test", (1, 12))
    group = original, child
    host = CargoClock("host", "mac-1", "ns")
    vm = CargoClock("vm", "linux-1", "ns")
    watch = CargoProcess(9, 1, 9, 2, 65534, "watch", "test", (1, 9))
    reader = replace(watch, pid=8, image="observer", directory=(1, 8))
    scope = CargoScope((b"b" * 32, b"c" * 32, b"n" * 16), ("check", "lifecycle"), 7,
                       watch, reader, ("control", "observe", "tail", "out", "err", "write"), host, vm,
                       LINUX_CHECKS["build"], 1, (0, 41), ((0, 10, 17),))

    # PI-2 至 PI-4 先区分未调用、调用边界缺失和确已进入。返回状态不得代替原 wait。
    def stop_cases(scope):
        handle = CargoHandle(scope, watch, original, 9, ("cloexec", "exclusive", "waitable"))
        request = CargoRequest(handle, "SIGINT", 0, scope.locks, reader)
        before = [("H", None), ("issue", "P"), ("P", None), ("issue", "A"), ("A", None),
                  ("issue", "C"), ("C", None), ("creating", None), ("created", original),
                  ("pidfd", handle), ("B", None), ("compile", None)]
        stop = [("stop", "frontend-exit"), ("stop", "cancelled"), ("drain", None), ("frontend", None)]
        events = before + stop
        reserve = ("reserve", request)
        enter = ("enter", request)
        response = ("return", (request, 0))
        wait = [("ready", original), ("waiting", original), ("wait", (original, -2)), ("observed", reader)]

        def cancel(actions, *, occurrence=None, cutoff=SECOND, at=None):
            rows = []
            for seq, (action, value) in enumerate(actions, 1):
                local = action in ("issue", "frontend") or action == "stop" and value == "frontend-exit"
                instant = at if at is not None and action == "enter" else seq
                rows.append(CargoEvent(seq, instant, host if local else vm, scope, action, value,
                                       occurrence if action == "exit" else None))
            return cargo_stop(rows, original, group, scope=scope, cutoffs=(SECOND, cutoff))

        sent = [*events, reserve, enter, response]
        result = cancel([*sent, *wait])
        if (result.reason, result.state, result.attempts, result.code, result.result, result.eligible) != (
                "frontend-exit", "waited", 1, -2, 0, False):
            raise ValueError("未保留原进程请求、首因或退出")
        for n in (2, 8, 9, 10):
            state = cancel(before[:n] + stop)
            if state.state != "inflight" or state.attempts != 0 or state.eligible:
                raise ValueError("创建前或绑定前不能发信或凭空结案")
        if cancel(before[:2] + stop + [("empty", reader)]).state != "empty":
            raise ValueError("已撤销且无创建")
        reject("零创建", cancel, before[:8] + stop + [("empty", reader)])
        reject("撤销后派发", cancel, before[:2] + stop + before[2:3])
        reject("消费重放", cancel, [before[0], before[2], *stop])
        reject("原组", cancel, [*events, ("atomic", group)])
        reject("原组", cancel, [*events, ("atomic", (original,))])
        reject("重复", cancel, [*sent, reserve])
        reject("重复", cancel, [*sent, enter])
        reject("重复", cancel, [*sent, response])
        reject("wait 冲突", cancel, [*sent, *wait, wait[2]])
        reject("原句柄", cancel, [*before[:10], before[9], *stop])
        for change in (replace(handle, leader=child), replace(handle, leader=replace(original, start=99)),
                       replace(handle, leader=replace(original, image="other")), replace(handle, holder=reader),
                       replace(handle, flags=("shared",)), replace(handle, scope=replace(scope, namespace=12))):
            reject("原句柄", cancel, [*before[:9], ("pidfd", change), *before[10:], *stop])
        for bad in (replace(request, handle=replace(handle, serial=11)), replace(request, signal="SIGKILL"),
                    replace(request, flags=1), replace(request, locks=()), replace(request, observer=watch)):
            reject("请求身份", cancel, [*events, ("reserve", bad)])
        if not cancel(events).eligible:
            raise ValueError("完整条件未生效")
        if cancel([*events, ("deadline", None)], cutoff=len(events) + 1).state != "unresolved":
            raise ValueError("过期在途仍可派发")
        for n in (2, 8, 9):
            reject("请求身份", cancel, [*before[:n], *stop, reserve])
        if cancel([*before[:8], *stop, ("created", original), *wait[1:]]).state != "waited":
            raise ValueError("原创建返回后不能核对原 wait")
        for event in (("stop", "watch-lost"), ("stop", "conflict"), ("stop", "other")):
            r = cancel([*sent, event, *wait])
            if r.attempts != 1 or r.state != "unresolved" or r.eligible:
                raise ValueError("失权后覆盖了原尝试")
        reject("返回缺少", cancel, [*events, reserve, ("return", ())])
        for veto in (("exit", original), ("waiting", original), ("ready", original), ("lost", None),
                     ("stop", "observer-lost"), ("stop", "authority-lost"), ("stop", "lock-lost")):
            if cancel([*events, veto]).eligible:
                raise ValueError("撤权、退出或回收未封闭发送")
            reject("竞争", cancel, [*events, reserve, veto, enter])
        for tail, count in (([reserve], None), ([reserve, ("skip", request)], 0),
                            ([reserve, enter], 1), ([reserve, ("stop", "lock-lost"), ("skip", request)], 0)):
            r = cancel([*events, *tail])
            if r.attempts != count or r.eligible or r.result is not None:
                raise ValueError("占用后丢失调用或撤权仍可重发")
        for err in ("ESRCH", "EPERM", "EBADF", "EINTR", "EIO", None):
            tail = [] if err is None else [("return", (request, err))]
            r = cancel([*events, reserve, enter, *tail, *wait])
            if (r.state, r.attempts, r.result, r.code) != ("unresolved", 1, err, -2):
                raise ValueError("请求错误或返回缺失未隔离")
        for when in (16, 18, 19):
            r = cancel([*sent, ("exit", original), *wait], occurrence=when)
            if (r.state, r.attempts, r.code, r.conflict, r.eligible) != ("unresolved", 1, -2, True, False):
                raise ValueError("同刻或迟报退出抹去尝试")
        for stop_at in (20, 14 + 10 * SECOND):
            for delta in (-1, 0, 1):
                kw = dict(at=stop_at + delta, cutoff=20 if stop_at == 20 else 12 * SECOND)
                if delta < 0:
                    if cancel(sent[:-1], **kw).attempts != 1:
                        raise ValueError("提前到期")
                else:
                    reject("达到本端截止", cancel, sent[:-1], **kw)
    for command in (CARGO_REFERENCE, LINUX_CHECKS["build"]):
        stop_cases(replace(scope, argv=command))
    reject("原构建组", check_cargo_group, replace(original, image="other"), (replace(original, image="other"),))
    # PI-5、PI-6 完整证据包含原父回收，最后一条不能从两路接收数量倒推。
    births = ((1, 11, "born", original, watch), (2, 12, "born", child, original),
              (3, 13, "exit", child, 0), (4, 14, "reap", child, original),
              (5, 15, "exit", original, 0), (6, 16, "reap", original, watch))
    gone = {p: (p.directory, 3, "absent") for p in group}

    def synthetic_bytes(rows, cpus=(0,)):
        raw = tuple(repr(row).encode() for row in rows)
        parts, order = [], [None] * len(rows)
        for i, cpu in enumerate(cpus):
            records = []
            for pos in range(i, len(rows), len(cpus)):
                local = 11 + len(records)
                records.append((local, pos + 1, raw[pos]))
                order[pos] = (cpu, local)
            n = len(records)
            span = (17, 17 + sum(len(row[-1]) for row in records))
            parts.append(CargoPartition(cpu, vm, 10, 10 + n, n, 0, 10 + n, span, tuple(records)))
        return dict(raw=raw, span=(41, 41 + sum(map(len, raw))), partitions=tuple(parts), order=tuple(order))

    def witness(proof, rows, **fields):
        raw = tuple(str(row).encode() for row in rows)
        cpus = fields.get("scope", proof.scope).producers
        ranges = []
        for i, cpu in enumerate(cpus):
            records = tuple((local, pos, value) for local, (pos, value) in
                            enumerate(list(enumerate(raw, 1))[i::len(cpus)], 11))
            ranges.append((cpu, 10, 10 + len(records), (17, 17 + sum(map(len, raw[i::len(cpus)]))), records))
        return replace(proof, events=rows, raw=raw, span=(41, 41 + sum(map(len, raw))),
                       ranges=tuple(ranges), **fields)

    owner = witness(CargoWitness(scope, watch, "control", (), gone, (), (), (), (), ()), births)
    other = witness(CargoWitness(scope, reader, "observe", (), dict(gone), (), (), (), (), ()), births)
    rights = ((watch, "control", ("request-original", "wait-original")),
              (reader, "observe", ("observe-only",)), ("independent", "tail", ("record-only",)))
    tree = (scope, group, ((original, 0),), owner)
    source = CargoJournal(scope, "tail", rights, 1, 20, 0, 6, 6, 0, births, (), (), (), (), (),
                          **synthetic_bytes(births))
    coverage = dict(first=10, last=17, journal=source)
    cargo_tree_exit(*tree, other, **coverage)
    reject("独立见证", cargo_tree_exit, *tree, None, **coverage)
    reject("原事件范围", cargo_tree_exit, *tree, other, first=10, last=17, journal=None)
    # 三路共同平移也不能改写开工前的独立起点。
    shifted = tuple(n + 1 for n in source.span)
    reject("预绑定起点", cargo_tree_exit, *tree[:3], replace(owner, span=shifted), replace(other, span=shifted),
           first=10, last=17, journal=replace(source, span=shifted))
    # 独立全序缺失时，分区内相邻的记录不能靠时刻排序拼成一条完整轨迹。
    split = replace(scope, partitions=((2, 10, 17), (5, 10, 17)))
    split_source = replace(source, scope=split, **synthetic_bytes(births, split.producers))
    split_tree = (split, group, tree[2], witness(owner, births, scope=split), witness(other, births, scope=split))
    cargo_tree_exit(*split_tree, first=10, last=17, journal=split_source)
    a, b = split_source.partitions
    for why, changed in (
            ("预绑定分区", dict(partitions=(a,))),
            ("分区时基", dict(partitions=(a, replace(b, clock=host)))),
            ("丢失", dict(partitions=(replace(a, lost=1), b))),
            ("计数", dict(partitions=(a, replace(b, attempts=b.attempts + 1)))),
            ("分区序号", dict(partitions=(a, replace(b, records=(*b.records[:2], (1, *b.records[2][1:])))))),
            ("独立因果", dict(order=())),
            ("全序原件", dict(order=split_source.order[::-1])),
            ("分区范围", dict(partitions=(a, replace(b, span=tuple(v + 1 for v in b.span)))))):
        reject(why, cargo_tree_exit, *split_tree, first=10, last=17, journal=replace(split_source, **changed))
    drift = replace(a, span=tuple(v + 1 for v in a.span))
    skewed = tuple(replace(proof, ranges=((*proof.ranges[0][:3], drift.span, proof.ranges[0][4]),
                                          proof.ranges[1])) for proof in split_tree[3:])
    reject("分区范围", cargo_tree_exit, *split_tree[:3], *skewed, first=10, last=17,
           journal=replace(split_source, partitions=(drift, b)))
    threaded = (*births[:2], (3, 12, "thread", child, 13), (4, 13, "thread-exit", child, 13),
                *((seq + 2, *row) for seq, *row in births[2:]))
    threaded_source = replace(source, events=threaded, attempts=8, final=8, **synthetic_bytes(threaded))
    cargo_tree_exit(*tree[:3], witness(owner, threaded), witness(other, threaded),
                    **{**coverage, "journal": threaded_source})
    only_thread = threaded[:4]
    reject("原树", cargo_tree_exit, *tree[:3], witness(owner, only_thread), witness(other, only_thread),
           first=10, last=17, journal=replace(threaded_source, events=only_thread, attempts=4, final=4,
                                            **synthetic_bytes(only_thread)))
    live_thread = (*threaded[:3], (4, 13, "exit", child, 0), *threaded[4:])
    reject("仍有线程", cargo_tree_exit, *tree[:3], witness(owner, live_thread),
           witness(other, live_thread), first=10, last=17,
           journal=replace(threaded_source, events=live_thread, **synthetic_bytes(live_thread)))
    reject("进程事件", cargo_tree_exit, *tree, replace(other, events=births[::2]), **coverage)
    # 同一 TID 的第二次出现没有独立的创建身份，不能把上一次退出拿来证明它已退净。
    recycled = (*threaded[:4], (5, 13, "thread", child, 13), (6, 13, "thread-exit", child, 13),
                *((seq + 2, *row) for seq, *row in threaded[4:]))
    reject("线程身份", cargo_tree_exit, *tree[:3], witness(owner, recycled), witness(other, recycled),
           first=10, last=17, journal=replace(source, events=recycled, attempts=10, final=10,
                                            **synthetic_bytes(recycled)))
    reject("当前路径", cargo_tree_exit, *tree, replace(other, gone={
        **gone, child: (child.directory, 3, "present")}), **coverage)
    for why, changed in (
            ("父先退", (*births[:2], (3, 13, "exit", original, 0), *births[3:])),
            ("原父", (*births[:3], (4, 14, "reap", child, watch), *births[4:])),
            ("断序", (*births[:2], (1, *births[2][1:]), *births[3:])),
            ("原树", births[:-1]), ("映像", (*births[:2], (3, 13, "exec", child, "other"), *births[3:]))):
        altered = replace(source, events=changed, attempts=len(changed), final=len(changed),
                          **synthetic_bytes(changed))
        reject(why, cargo_tree_exit, *tree[:3], witness(owner, changed), witness(other, changed),
               **{**coverage, "journal": altered})
    for missed in (births[:-1], (births[0], (2, *births[-2][1:]), (3, *births[-1][1:]))):
        reject("进程事件", cargo_tree_exit, *tree[:3], replace(owner, events=missed),
               replace(other, events=missed), **coverage)
    reject("原构建组", check_cargo_group, original, (original, replace(child, directory=original.directory)))
    reject("后代", check_cargo_group, original, (original, replace(child, parent=99)))
    reject("构建成员", check_cargo_group, original, (original, replace(child, group=8)))
    projection = [name + " 1GiB / 4GiB" for name in DB_NAMES]
    if (cargo_ceiling(3073 * MIB, 4096 * MIB, 2048 * MIB, projection) < 1536 * MIB
            or cargo_ceiling(3072 * MIB, 4096 * MIB, 2048 * MIB, projection) >= 1536 * MIB
            or cargo_pids((32, 2, 29, 0, 3))):
        raise ValueError("内存或任务预算错误")
    reject("PID", cargo_pids, (32, 2, 30, 0, 3))
    for argv, stages, spare, raw, kept in (
            (CARGO_REFERENCE, (15, 25, 60, 60, 300, 12, 30, 8, 12), 51, 285560458, 761660682),
            (LINUX_CHECKS["build"], (20, 40, 60, 300, 2800, 12, 90, 8, 12), 231, 1624203658, 4185884682)):
        window = cargo_target(argv).window
        costs = cargo_overhead(argv=argv, per_pair=3 * MIB, per_frame=128,
                               other=65536 * (window // SECOND + 4) + 32 * MIB)
        deadline = cargo_deadline(0, [n * SECOND for n in stages], [n * SECOND for n in (2, 4, 8, 3)],
                                  window=window)
        if (deadline != (spare + stages[0]) * SECOND or sum(costs[:3]) != raw or costs[3] != kept):
            raise ValueError("用途时窗或留存上界不符")

    reject("混用", cargo_capacity, 1536 * MIB, 1536 * MIB, (32, 2, 29, 0, 3),
           sample=("complete",), batch="a" * 32, conditions=(), extra=MIB, drain=MIB, estimate=(MIB, MIB))
    for delta in (-1, 0, 1):
        at = 11 * SECOND + delta
        if delta < 0:
            cargo_deadline(at, (), limits, stopped=SECOND)
        else:
            reject("达到截止", cargo_deadline, at, (), limits, stopped=SECOND)
    payload = b"z" * MIB
    routes = ("stdout", "stderr")
    output = [(key, payload) for key in routes] + [(key, None) for key in routes]
    expected = dict.fromkeys(routes, (MIB, hashlib.sha256(payload).hexdigest()))
    stream_args = expected, dict.fromkeys(routes, MIB), 2 * MIB
    cargo_streams(output, *stream_args)
    for key in routes:
        chunks = iter([(key, b"!"), *output])
        reject("越界", cargo_streams, chunks, *stream_args)
        if next(chunks, None) is not None:
            raise ValueError("输出超限未排空")

    # 用独立的固定偏移组成帧。只用于核对内存里的原字节，不调用 StopSession。
    identity = b"b" * 32 + b"c" * 32 + b"n" * 16
    initial = b"OA01MI" + bytes(4) + identity + b"i" * 16 + bytes(8)
    args = dict(session=scope.session, clock=host, owner=9, child=11, start=1, ready=800)

    def records(count=7200, axis=host, offset=0):
        for seq, action in enumerate(b"HPACB" + b"T" * count + b"R", 1):
            at = seq * 100 if seq <= 5 else 1000 + (min(seq, count + 5) - 6) * 500_000_000
            at += offset + (100 if seq == count + 6 else 0)
            tail = (seq.to_bytes(4, "big") + identity + seq.to_bytes(16, "big")
                    + (9).to_bytes(4, "big") + (11 if seq >= 5 else 0).to_bytes(4, "big"))
            request = b"OA01L" + bytes([action]) + tail
            reply = b"OA01M" + (b"E" if seq == count + 5 else bytes([action])) + tail
            yield CargoExchange(at, at + 10, at + 20, at + 30, request, reply, axis)

    if cargo_frames(initial, records(), **args) != 3_599_500_001_130:
        raise ValueError("长会话收尾时序不符")
    remote = list(records(1200, vm))
    short = dict(args, clock=vm, window=600 * SECOND)
    if cargo_frames(initial, remote, **short) != 599_500_001_130:
        raise ValueError("小目标原时窗错误")
    reject("断流", cargo_frames, initial, [*remote[:4], replace(remote[4], clock=host)], **short)
    reject("超量", cargo_frames, initial, records(1201, vm), **short)
    prefix = []
    for row in records():
        prefix.append(row)
        if len(prefix) == 6:
            break
    last = prefix.pop()
    for code in (b"F", b"D", b"X"):
        bad = replace(last, response=last.response[:5] + code + last.response[6:])
        reject("响应", cargo_frames, initial, [*prefix, bad], **args)
    reject("撤销", cargo_frames, initial, [*prefix, last], stopped=last.written, **args)
    reject("没有完成", cargo_frames, initial, [*prefix, last], **args)

    # 两个独立起点。同一批只用挑战和观察原件关联，不对两个起点做减法。
    def http(**data):
        body = json.dumps(data, separators=(",", ":")).encode()
        return (b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                + str(len(body)).encode() + b"\r\n\r\n" + body)

    total, limit = 4096 * MIB, 1536 * MIB
    engine = ("synthetic", "linux", "2", total)
    db = "".join(f"/{name} {i:064x} running healthy 2026-12-18T00:00:00Z 0\n"
                 for i, name in enumerate(DB_NAMES, 1)).encode()
    db_ids = database_rows(db)
    raw = (f"{limit}\n1024\n2048\nlow 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0\n"
           f"MemTotal: {total // 1024} kB\nMemAvailable: {3073 * 1024} kB\n").encode()
    pids = (32, 8, 29, 0, 3)

    def readings(clock, channel, times, *, fault=False):
        marks = [(i * SECOND + 21, "tick") for i in range(1 + times[-1] // SECOND)]
        if fault:
            phases = ("dispatch", "stop", "exit", "closed") if len(times) == 4 else (
                "dispatch", "bound", "stop", "exit", "closed")
        else:
            phases = ("dispatch", "bound", "exit", "accept")
        marks.extend(zip(times, phases))
        rows = []
        for seq, (end, phase) in enumerate(sorted(marks), 1):
            local = clock == host
            value = MemorySample(end, 1, 0, 4096, 0, 0) if local else raw
            rows.append(CargoSample(seq, clock, phase, end - 20, end, value, channel, () if local else pids))
        return tuple(rows)

    files = tuple((k, "f/" + k, 10, "a" * 64, 0o644) for k in ("local", "index", "archive", "expanded"))
    base_inputs = CargoInputs("a" * 32, "b" * 64, "c" * 64, "d" * 64, ("/example", (3, 11, 0), "e" * 64),
                              CARGO_REFERENCE, LINUX_IMAGE, LINUX_TOOLCHAIN, "cold", "warm", files, None, 1)
    # PI-1 两份独立声明只描述合成输入。原件摘要、库摘要和归档校验和分开。
    import tomllib
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    versions = {"rustix": "1.1.5", "bitflags": "2.13.2", "linux-raw-sys": "0.12.1"}
    packages = {p["name"]: p for p in lock["package"] if versions.get(p["name"]) == p["version"]}
    if (packages.keys() != versions.keys() or sorted(packages["rustix"]["dependencies"]) !=
            ["bitflags 2.13.2", "errno", "libc", "linux-raw-sys", "windows-sys 0.61.2"]
            or any(packages[name].get("dependencies") for name in ("bitflags", "linux-raw-sys"))):
        raise ValueError("看护候选与目标锁文件不符")
    locked = tuple((name, v, packages[name]["checksum"]) for name, v in versions.items())
    declared = ("rustc", "cc", "ld", "sysroot", "watch", "build.rs", "build-output",
                "rustix", "bitflags", "linux-raw-sys")
    paths = ("bin/rustc", "bin/cc", "bin/ld", "sysroot.manifest", "source/stop_watch.rs",
             "rustix/build.rs", "rustix/output", "deps/librustix.rlib", "deps/libbitflags.rlib",
             "deps/liblinux_raw_sys.rlib")
    approved = tuple((role, path, ("baseline", i), "regular-ro", 1, 100, f"{i:064x}")
                     for i, (role, path) in enumerate(zip(declared, paths), 1))
    measured = (
        ("rustc", "bin/rustc", ("baseline", 1)), ("cc", "bin/cc", ("baseline", 2)),
        ("ld", "bin/ld", ("baseline", 3)), ("sysroot", "sysroot.manifest", ("baseline", 4)),
        ("watch", "source/stop_watch.rs", ("baseline", 5)), ("build.rs", "rustix/build.rs", ("baseline", 6)),
        ("build-output", "rustix/output", ("baseline", 7)), ("rustix", "deps/librustix.rlib", ("baseline", 8)),
        ("bitflags", "deps/libbitflags.rlib", ("baseline", 9)),
        ("linux-raw-sys", "deps/liblinux_raw_sys.rlib", ("baseline", 10)))
    scanned = tuple((*item, "regular-ro", 1, 100, hex(i)[2:].zfill(64)) for i, item in enumerate(measured, 1))
    flags = ("--edition=2024", "--forbid", "unsafe_code", "--extern", "rustix=deps/librustix.rlib",
             "-L", "dependency=deps", "source/stop_watch.rs", "-o", "/out/stop-watch")
    config = ("std", "process", "fs", "event")
    options = dict(consumed=(), readonly=True, empty=True, max_files=14, max_bytes=1040)
    scenarios = [(command, case) for command in (LINUX_CHECKS["build"], CARGO_REFERENCE) for case in (1, 2, 3)]
    for command, case in (*scenarios, (CARGO_REFERENCE, 7)):
        purpose = (command, "b" * 64, "c" * 64, LINUX_IMAGE, LINUX_TOOLCHAIN)
        approval = CargoBootstrap("independent", purpose, "linux_raw", config, locked, flags, approved)
        received = CargoBootstrap("inventory", (command, "b" * 64, "c" * 64, LINUX_IMAGE, LINUX_TOOLCHAIN),
                                  "linux_raw", ("std", "process", "fs", "event"), locked, flags, scanned)
        small = command == CARGO_REFERENCE
        batch = ("a" if small else "1") * 30 + f"{case:02d}"
        reference = replace(base_inputs, batch=batch, argv=command, bootstrap=approval, case=case)
        actual = replace(base_inputs, batch=batch, argv=command, bootstrap=received, case=case)
        if case == 1 and not small:
            reject("例号", check_cargo_inputs, replace(reference, case=7), replace(actual, case=7), **options)
        if case == 1:
            reject("构建批次", check_cargo_inputs, reference, replace(actual, batch="2" * 32), **options)
            reject("构建批次", check_cargo_inputs, reference, actual, **{**options, "consumed": (batch,)})
            if check_cargo_inputs(reference, actual, **options) != (1040, 14):
                raise ValueError("引导清单未计入上界")
            for why, change in (
                    ("未独立核准", None), ("未独立核准", received),
                    ("引导闭包", replace(approval, files=approved[:-1]))):
                reject(why, check_cargo_inputs, replace(reference, bootstrap=change), actual, **options)
            for why, change in (
                    ("不可读", None), ("闭包", replace(received, files=scanned[:-1])),
                    ("闭包", replace(received, files=scanned + scanned[-1:])),
                    ("引导用途", replace(received, purpose=(*purpose[:-1], "1.99.0"))),
                    ("引导特性", replace(received, features=config[:-1])),
                    ("引导依赖", replace(received, crates=locked[:2])),
                    ("引导参数", replace(received, flags=flags + ("-L", "/host"))),
                    ("引导对象", replace(received, files=((*scanned[0][:2], ("target", 1), *scanned[0][3:]), *scanned[1:]))),
                    ("引导对象", replace(received, files=((*scanned[0][:3], "symlink", *scanned[0][4:]), *scanned[1:]))),
                    ("引导清单不符", replace(received, files=((*scanned[0][:-1], "a" * 64), *scanned[1:])))):
                reject(why, check_cargo_inputs, reference, replace(actual, bootstrap=change), **options)
            reject("文件过多", check_cargo_inputs, reference, actual, **{**options, "max_files": 13})
        inputs = actual
        key = inputs.binding()
        session = key, b"C" * 32, b"N" * 16
        identity = b"".join(session)
        initial = b"OA01MI" + bytes(4) + identity + b"i" * 16 + bytes(8)
        group_scope = replace(scope, session=session, argv=command, case=case,
                              endpoints=(*scope.endpoints[:5], "target"))
        local = tuple(records(6, host, 6 * SECOND))
        remote = tuple(records(6, vm, SECOND))
        dispatch, bound = local[1].written, local[4].received
        exited = dispatch + SECOND
        closed = local[-1].received + 200
        accepted = closed + 300
        host_rows = readings(host, "control", (dispatch, bound, exited, accepted))
        remote_exit, end = remote[7 if case == 7 else 6].sent - 5000, remote[-1].received + 200

        def overlap(rows, observed_exit=remote_exit):
            departure = observed_exit + 100
            index = next(i for i, row in enumerate(rows) if row.end > departure)
            return vm, "tail", 100, rows[index - 1], departure, rows[index], end

        vm_rows = readings(vm, "tail", (remote[1].received, remote[4].received, remote_exit, end))
        journal = tuple((i, (remote[3].received if k == "born" else remote[4].received) + t, k, p, detail)
                        for i, t, k, p, detail in births)
        retained = replace(source, scope=group_scope, events=journal, closed=end, samples=vm_rows,
                           **synthetic_bytes(journal), overlap=overlap(vm_rows),
                           eof=(remote_exit - 2, remote_exit - 1),
                           streams=(("out", expected["stdout"]), ("err", expected["stderr"])))
        watch_proof = witness(owner, journal, scope=group_scope)
        independent = witness(other, journal, scope=group_scope)
        peer = CargoPeer(group_scope, initial, remote, vm_rows, watch_proof, independent, 100, SECOND,
                         remote_exit, remote_exit + 200, end, None, ("tail", remote_exit + 100, len(vm_rows), end))
        terminal = (("watch", 0), ("client", 0), ("container", 0), ("restart", 0), ("oom", 0))
        closure = CargoClosure(5 * SECOND + 40, 5 * SECOND + 90, 6 * SECOND, ((original, 0),), exited + 20,
                               ("observe", exited + 200, 0), exited, exited + 150, exited + 300, closed, accepted,
                               terminal, None, retained)
        phases = ("prepare", "compile", "artifact", "exit", "prepare", "dispatch", "candidate", "exit")
        times = [5 * SECOND + 100 * i for i in range(1, 7)] + [exited + 60, closed + 60]
        pairs = []
        for i, (phase, at) in enumerate(zip(phases, times), 1):
            stats = tuple(http(id=cid, name="/" + name, os_type="linux", read=f"2026-12-18T00:00:01.{i}Z",
                               memory_stats=dict(usage=1024 * MIB, limit=total, stats=dict(inactive_file=0)))
                          for (cid, _, _), name in zip(db_ids, DB_NAMES))
            pairs.append(CargoPair(phase, host, at, at + 50, cargo_target(command).window,
                                   (engine, db), stats, (engine, db), i))
        path = "debug/examples/reference" if small else "debug/OnlyAlpha"
        item = CargoFile(key, path, 1, 2, 65534, stat.S_IFREG | 0o755, 1, (path,), 1, hashlib.sha256(b"x").hexdigest())
        artifact = (item, item, item, [b"x"], [b"x"], 1)
        streams = (output, *stream_args)
        devices = tuple((name, free, 0, 1, 500, 1) for name, free in
                        (("host", (4096 if small else 8192) * MIB), ("vm", 2048 * MIB), ("tmpfs", 16 * MIB)))
        writes = tuple((name, disk, n * MIB, entries, (16 if name == "tmp" else n) * MIB, entries)
                       for name, disk, n in (("source", "host", 1), ("registry", "vm", 1), ("workspace", "vm", 1),
                                             ("target", "vm", 1), ("tmp", "tmpfs", 1),
                                             ("logs", "host", 800 if small else 4100),
                                             ("readback", "host", 1), ("backing", "host", 1024))
                       for entries in (16 if name == "registry" else 10,))
        layout = tuple((name, disk, name, key, "readonly" if name in ("source", "registry") else "exclusive-empty",
                        1, 4096, 4096, 1) for name, disk, *_ in writes)
        first = CargoBudget(reference, options,
                            devices, writes, dict(swap=limit, pids=pids, sample=None, estimate=(MIB, 500 * MIB),
                                                  extra=20 * MIB, drain=20 * MIB),
                            tuple(n * SECOND for n in ((15, 25, 60, 60, 300, 12, 30, 8, 12) if small else
                                                       (20, 40, 60, 300, 2800, 12, 90, 8, 12))),
                            (2 * SECOND, 4 * SECOND, 8 * SECOND, 3 * SECOND),
                            dict(per_pair=3 * MIB, per_frame=128, other=65536 * (604 if small else 3604) + 32 * MIB),
                            (5 * SECOND,) + (10,) * 8, layout, ("postgres-volume", "clickhouse-volume"))
        reject("首测缺少", first.check, inputs, limit, streams, artifact)
        proof = tuple((k, u, n, key, hashlib.sha256(k.encode()).hexdigest())
                      for k, u, n in first.measurement_items(limit, streams, artifact))
        budget = replace(first, measurement=proof)
        args = dict(inputs=inputs, budget=budget, session=session, initial=initial, exchanges=local, actors=group,
                    closure=closure, streams=streams, artifact=artifact, pairs=pairs, engine=engine, original=db_ids,
                    limit=limit, samples=host_rows, scope=group_scope, peer=peer)
        if case == 1:
            result = verify_cargo_trace(**args)
            if (result["pairs"], result["synchronous_pair_ns"], result["vm_union_ns"]) != (8, 400, 20 * len(vm_rows)):
                raise ValueError("独立观察或同步开销不符")
            reject("交接", verify_cargo_trace, **{**args, "peer": replace(
                peer, handoff=("tail", remote_exit + 101, len(vm_rows), end))})
            # 两端分别完整，但 VM 在宿主已确认退出后收到的应答之后才观察到退出。
            late = remote[7].received + 100
            late_rows = readings(vm, "tail", (remote[1].received, remote[4].received, late, end))
            late_peer = replace(peer, samples=late_rows, exited=late, ready=late + 200,
                                handoff=("tail", late + 100, len(late_rows), end))
            for reason, changes in (
                    ("在途", dict(peer=replace(peer, archive=(1, b"T")))),
                    ("在途", dict(closure=replace(closure, outstanding=(1, b"T")))),
                    ("退出先后", dict(peer=late_peer, closure=replace(closure, journal=replace(
                        retained, samples=late_rows, overlap=overlap(late_rows, late))))),
                    ("首测上界", dict(budget=replace(budget, measurement=proof[1:]))),
                    ("交接采样", dict(peer=replace(peer, samples=(replace(vm_rows[0], clock=host), *vm_rows[1:])))),
                    ("末点", dict(peer=replace(peer, samples=vm_rows[:-1]))),
                    ("原事件范围", dict(closure=replace(closure, journal=()))),
                    ("撤销", dict(closure=replace(closure, stopped=accepted))),
                    ("原退出", dict(closure=replace(closure, terminal=terminal[:-1])))):
                reject(reason, verify_cargo_trace, **{**args, **changes})
            # PI-6 两路共漏、末条丢失、跨域换钟和交接空洞均独立拒绝。
            for why, evidence in (
                    ("权限", replace(retained, access=(*rights, ("uid:65534", "tail", ("write",))))),
                    ("权限", replace(retained, access=(rights[0], (reader, "observe", ("signal",)), rights[2]))),
                    ("计数", replace(retained, attempts=7)), ("计数", replace(retained, lost=1)),
                    ("原字节", replace(retained, raw=retained.raw[:-1])),
                    ("原字节", replace(retained, span=(41, retained.span[1] - 1))),
                    ("字节范围", replace(retained, span=tuple(n + 1 for n in retained.span))),
                    ("计数", replace(retained, baseline=6)), ("计数", replace(retained, final=7)),
                    ("交接", replace(retained, opened=peer.opened + 1)),
                    ("交接", replace(retained, samples=vm_rows[:-1])),
                    ("交接", replace(retained, streams=())),
                    ("正常原组", replace(retained, requests=(("enter", original),)))):
                reject(why, verify_cargo_trace, **{**args, "closure": replace(closure, journal=evidence)})
            for kept_events in (journal[:-1], (journal[0], (2, *journal[-2][1:]), (3, *journal[-1][1:]))):
                missing = replace(peer, watch=replace(watch_proof, events=kept_events),
                                  observation=replace(independent, events=kept_events))
                reject("进程事件", verify_cargo_trace, **{**args, "peer": missing})
            reject("读回", verify_cargo_trace, **{**args, "artifact": (*artifact[:4], [b"y"], 1)})
            reject("正常原组", verify_cargo_trace, **{**args, "closure": replace(
                closure, journal=replace(retained, requests=None))})
            # 保持首测原件和额度一致，单独证明 10 个名额无法容纳新清单。
            tight = replace(budget, writes=tuple((*row[:3], 10, *row[4:]) if row[0] == "registry" else row
                                                 for row in writes),
                            measurement=tuple((k, u, 10 if k == "vm.registry.entries" else n, batch, src)
                                              for k, u, n, batch, src in proof))
            reject("原件或展开", verify_cargo_trace, **{**args, "budget": tight})
            reject("引导根", verify_cargo_trace, **{**args, "budget": replace(
                budget, protected=(*budget.protected, scanned[0][2]))})
            reject("EOF", verify_cargo_trace, **{**args, "streams": (output[:-1], *stream_args)})
            reject("原 Cargo wait", verify_cargo_trace, **{**args, "closure": replace(closure, waits=())})
            writing = replace(peer, watch=replace(watch_proof, writers=(child,)))
            reject("写端", verify_cargo_trace, **{**args, "peer": writing})
            reduced = replace(budget, inventory={**options, "max_bytes": 1039})
            reject("上界", verify_cargo_trace, **{**args, "budget": reduced})
            reject("撤销", verify_cargo_trace, **{**args, "peer": replace(peer, stopped=end - 1)})
            for why, sample in (("末点告警", raw.replace(b"3146752", b"3145728")),
                                ("停验线", raw.replace(b"3146752", b"1572864"))):
                changed = (*vm_rows[:-1], replace(vm_rows[-1], value=sample))
                reject(why, verify_cargo_trace, **{**args, "peer": replace(peer, samples=changed),
                                                  "closure": replace(closure, journal=replace(retained, samples=changed))})
            gap = tuple(s for s in vm_rows if not (s.phase == "tick" and s.end == SECOND + 21))
            gap = tuple(replace(s, seq=i) for i, s in enumerate(gap, 1))
            reject("定时点不全", verify_cargo_trace, **{**args, "peer": replace(peer, samples=gap,
                   handoff=("tail", remote_exit + 100, len(gap), end)),
                   "closure": replace(closure, journal=replace(retained, samples=gap, overlap=overlap(gap)))})
            continue

        handle = CargoHandle(group_scope, watch, original, 9, ("cloexec", "exclusive", "waitable"))

        def opening(right, compile_at):
            events = [(vm, right[0].received, "H", None), (host, dispatch, "issue", "P")]
            if len(right) > 1:
                for i, letter in enumerate(("P", "A", "C"), 1):
                    if i > 1:
                        events.append((host, local[i].written, "issue", letter))
                    events.append((vm, right[i].received, letter, None))
                events.extend(((vm, right[3].received + 1, "creating", None),
                               (vm, journal[0][1], "created", original),
                               (vm, right[4].sent - 1, "pidfd", handle), (vm, right[4].received, "B", None),
                               (vm, compile_at, "compile", None)))
            return events

        # IO-3 原 pidfd 首次可读在前，原 wait 在后。通知宿主不等待确认。
        if case == 7:
            reject("例号", verify_cargo_trace, **args)
            linker = CargoProcess(13, 12, 11, 13, 65534, "ld", "test", (1, 13))
            actors = (*group, linker)
            absent = {**gone, linker: ((1, 13), 3, "absent")}
            hs, vs = local[6].received + 200, remote[6].received + 200
            compile_at, link_at = remote[4].received + 20, remote[4].received + 30
            # 原始创建、写区和收尾按独立源序列核算，不由 observed 或进程表倒推。
            start_rows = ((journal[0][1], "born", original, watch), (compile_at, "born", child, original),
                          (link_at, "born", linker, child), (link_at + 1, "writer-open", linker, "target"))
            link_end = ((vs - 8, "writer-close", linker, "target"),
                        (vs - 7, "exit", linker, 0), (vs - 6, "reap", linker, child))
            compile_end = ((vs - 5, "exit", child, 0), (vs - 4, "reap", child, original))
            root_exit, root_wait = (vs - 2, "exit", original, 0), (vs + 5, "reap", original, watch)

            def numbered(rows):
                return tuple((i, *row) for i, row in enumerate(rows, 1))

            facts = numbered((*start_rows, *link_end, *compile_end, root_exit, root_wait))
            events = opening(remote, compile_at)
            events.extend(((vm, link_at, "link", None), (vm, vs, "ready", original),
                           (vm, vs, "stop", "exit-before-wait"), (vm, vs + 1, "drain", None),
                           (vm, vs + 2, "notify", None), (vm, vs + 3, "waiting", original),
                           (vm, vs + 5, "wait", (original, 0)), (vm, vs + 6, "observed", reader),
                           (host, hs, "stop", "cancelled")))
            history = tuple(CargoEvent(seq, at, axis, group_scope, kind, value,
                                       arbitration=42 if axis == vm and kind in ("ready", "stop") else None)
                            for seq, (axis, at, kind, value) in enumerate(events, 1))
            local_samples = readings(host, "control", (dispatch, bound, hs, exited, accepted), fault=True)
            remote_samples = readings(vm, "tail", (remote[1].received, remote[4].received, vs, remote_exit, end),
                                      fault=True)
            pending_t = (remote[5].sent, remote[5].request, b"")
            host_t = (local[5].sent, local[5].request)
            archive = (*host_t, local[5].written, local[5].response, vs + 7, remote[5].response)
            for completed, pending, in_flight in (
                    (5, (), ()), (5, pending_t, host_t), (5, pending_t, archive),
                    (6, (remote[6].sent, remote[6].request, b""), (local[6].sent, local[6].request)),
                    (7, (), ()), (6, (), ())):
                left, right = local[:completed], remote[:completed]
                notice = CargoExitNotice(group_scope, handle, 0, ("POLLIN",), 42, left, right, pending, in_flight,
                                         (vs - 2, vs, vs, vs + 1, vs + 2, vs + 3, vs + 5, vs + 6), hs,
                                         (remote_exit, remote_exit + 100, end, exited, exited + 20, exited + 200,
                                          closed, accepted))
                evidence = replace(retained, events=facts, attempts=len(facts), final=len(facts),
                                   **synthetic_bytes(facts), samples=remote_samples, overlap=overlap(remote_samples),
                                   eof=(vs + 4, vs + 6), receipt=notice)
                interrupted = replace(peer, exchanges=right, stopped=vs, samples=remote_samples,
                                      archive=in_flight[4:],
                                      handoff=("tail", remote_exit + 100, len(remote_samples), end),
                                      watch=witness(watch_proof, facts, gone=absent),
                                      observation=witness(independent, facts, gone=absent))
                failure = replace(closure, candidate=None, accepted=None, stopped=hs, journal=evidence,
                                  outstanding=in_flight[:4],
                                  terminal=(("watch", 125), ("client", 125), ("container", 125), *terminal[3:]))
                fault = dict(args, events=history, exchanges=left, peer=interrupted, closure=failure,
                             actors=actors, pairs=pairs[:6], samples=local_samples, pending=pending,
                             finished=accepted, artifact=(1,))
                if verify_cargo_fault(**fault) != ("exit-before-wait", "reaped", 0, 0, True):
                    raise ValueError("第七例原 wait 或零请求收尾不符")
                if completed == 5 and not pending:
                    # 同步改原通知，确保拒绝来自未发 T 却有送达或归档记录。
                    for delivered, archived in ((host_t, ()), ((), archive[4:])):
                        altered = replace(evidence, receipt=replace(notice, in_flight=delivered + archived))
                        reject("未发请求混入在途字节", verify_cargo_fault, **dict(
                            fault, peer=replace(interrupted, archive=archived),
                            closure=replace(failure, journal=altered, outstanding=delivered)))
                if pending == pending_t and in_flight == host_t:
                    sent, request, _ = pending_t
                    for why, wrong in (
                            ("唯一未答请求", (sent, request[:5] + b"X" + request[6:], b"")),
                            ("残帧", (sent, request, remote[5].response[:1]))):
                        altered = replace(evidence, receipt=replace(notice, pending=wrong))
                        reject(why, verify_cargo_fault, **dict(
                            fault, pending=wrong, closure=replace(failure, journal=altered)))
                    wrong_delivery = (host_t[0], local[6].request)
                    altered = replace(evidence, receipt=replace(notice, in_flight=wrong_delivery))
                    reject("在途 T 送达或身份不符", verify_cargo_fault, **dict(
                        fault, closure=replace(failure, journal=altered, outstanding=wrong_delivery)))
                if in_flight == archive:
                    for wrong in ((*host_t, hs, *archive[3:]), (*archive[:4], vs, archive[5]),
                                  (*archive[:5], b""), (*host_t, *archive[2:4])):
                        altered = replace(evidence, receipt=replace(notice, in_flight=wrong))
                        reject("在途应答", verify_cargo_fault, **dict(
                            fault, peer=replace(interrupted, archive=wrong[4:]),
                            closure=replace(failure, journal=altered, outstanding=wrong[:4])))
            # 同一个 B + T 的完整对照，每次只改变一项。原通知的两端顺序也须独立匹配。
            for bad in (replace(notice, flags=1), replace(notice, poll=("POLLIN", "POLLHUP")),
                        replace(notice, arbitration=43),
                        replace(notice, poll=("POLLERR",)), replace(notice, received=hs + 1),
                        replace(notice, handle=replace(handle, serial=8)),
                        replace(notice, order=notice.order[:-1]), replace(notice, vm=right[:-1]),
                        replace(notice, host=left[:-1]), replace(notice, pending=pending_t), ()):
                reject("原通知", verify_cargo_fault, **dict(
                    fault, closure=replace(failure, journal=replace(evidence, receipt=bad))))
            # 同轮也可以跨刻度。独立端记录同一原序，两个时刻必须分别吻合。
            earlier = tuple(replace(r, at=vs - 1) if r.action == "ready" else r for r in history)
            times = (vs - 2, vs - 1, *notice.order[2:])
            seen = replace(evidence, receipt=replace(notice, order=times))
            if verify_cargo_fault(**dict(fault, closure=replace(failure, journal=seen), events=earlier)) != (
                    "exit-before-wait", "reaped", 0, 0, True):
                raise ValueError("同轮仲裁被误判为同时刻")
            altered = tuple(replace(r, value="pressure") if r.action == "stop" and r.clock == vm else r
                            for r in history)
            early_wait = tuple(replace(r, action="waiting") if r.action == "ready" else
                               replace(r, action="ready") if r.action == "waiting" else r for r in history)
            # 模拟先消费了退出状态，再收到就绪。仲裁行号和本端时钟仍连续。
            first_wait = tuple(replace(r, seq=i, at=vs if r.action in ("waiting", "wait") else r.at)
                               for i, r in enumerate((*history[:13], *history[17:19], *history[13:17],
                                                      *history[19:]), 1))
            for why, changed in (
                    ("同次仲裁", dict(events=tuple(replace(r, arbitration=43) if r.action == "ready" else r
                                                for r in history))),
                    ("原首因 pressure", dict(events=altered)), ("退出通知切点", dict(events=early_wait)),
                    ("wait 冲突", dict(events=first_wait)),
                    ("故障例号", dict(inputs=replace(inputs, case=4))),
                    ("前缀", dict(exchanges=left[:4], peer=replace(interrupted, exchanges=right[:4]))),
                    ("多个未答", dict(pending=(pending_t, pending_t))),
                    ("追发", dict(pending=(vs - 1, right[-1].request, b""))),
                    ("撤销", dict(exchanges=(*left[:-1], replace(left[-1], written=hs, received=hs)))),
                    ("原通知", dict(exchanges=left[:-1], peer=replace(interrupted, exchanges=right[:-1]))),
                    ("故障例号", dict(scope=replace(group_scope, case=3))),
                    ("故障例号", dict(inputs=replace(inputs, case=9))),
                    ("唯一原 Cargo", dict(closure=replace(failure, waits=failure.waits * 2))),
                    ("零请求", dict(closure=replace(failure, journal=replace(evidence, requests=((child,),))))),
                    ("外层", dict(closure=replace(failure, terminal=terminal))),
                    ("收尾", dict(closure=replace(failure, candidate=hs))), ("收尾", dict(artifact=artifact)),
                    ("达到截止，原首因 exit-before-wait", dict(finished=left[-1].written + 10 * SECOND))):
                reject(why, verify_cargo_fault, **dict(fault, **changed))

            # IO-4 共用同一份未改的 7A。只移动或替换后代收尾，重算每份副本的序号和字节范围。
            late_exit = (vs + 3, "exit", child, 0)
            later_write = (vs - 1, "write", linker, "target")
            adoption = (vs - 1, "adopt", child, (group_scope.namespace, 1))
            init_wait = (vs + 4, "reap", child, (group_scope.namespace, 1))
            variants = (
                (*link_end, root_exit, late_exit),
                (root_exit, later_write, (vs, "writer-close", linker, "target"),
                 (vs + 1, "exit", linker, 0), (vs + 2, "reap", linker, child), late_exit),
                (*link_end, compile_end[0], root_exit),
                (*link_end, root_exit, adoption, late_exit, init_wait),
            )

            def copy_tree(middle, *, prefix=start_rows):
                rows = numbered((*prefix, *middle, root_wait))
                changed = replace(evidence, events=rows, attempts=len(rows), final=len(rows), **synthetic_bytes(rows))
                readers = replace(interrupted, watch=witness(interrupted.watch, rows),
                                  observation=witness(interrupted.observation, rows))
                return dict(fault, closure=replace(failure, journal=changed), peer=readers)

            # 进程和终态全部吻合也必须有能构造持续写入反例的原链接器写端区间。
            reject("链接器写端", verify_cargo_fault, **copy_tree(
                (*link_end[1:], *compile_end, root_exit), prefix=start_rows[:3]))

            def check_isolation(record, expected_reason, position, remaining=(), tail=()):
                try:
                    verify_cargo_fault(**record)
                except CargoIsolation as error:
                    if (str(error) != expected_reason or error.seq != position or error.remaining != remaining
                            or error.followup != tail or error.state != "unresolved" or not error.stop_batch
                            or error.requests or error.successors or error.accepted or error.outer != "failure"):
                        raise ValueError("首错、续证或未决隔离处置不符") from error
                else:
                    raise ValueError("后到零退出或事后空表不能补证")

            def check_seventh(control, copies):
                if not control or len(copies) != 4:
                    raise ValueError("第七例缺少对照或反例")
                if verify_cargo_fault(**control) != ("exit-before-wait", "reaped", 0, 0, True):
                    raise ValueError("第七例未核实原件")
                # 根据原件位置独立指定首错、活子、未回收和仍持有的写端，不能从判定结果反推。
                cuts = ((8, (child,), (), ()), (5, (child,), (), (linker,)),
                        (9, (), (child,), ()), (8, (child,), (), ()))
                for record, variant, (seq, live, zombies, writers) in zip(copies, variants, cuts):
                    # 撤销、请求、交接、清点及控制字节必须原封不动。仅还原事件和由事件计算的字段。
                    altered = record["closure"].journal
                    rows = altered.events
                    base = control["closure"].journal
                    restored = replace(altered, events=base.events, raw=base.raw, span=base.span, order=base.order,
                                       partitions=base.partitions, attempts=base.attempts, final=base.final)
                    original_peer = control["peer"]
                    restored_peer = replace(record["peer"], watch=witness(record["peer"].watch, facts),
                                            observation=witness(record["peer"].observation, facts))
                    unchanged = dict(record, closure=replace(record["closure"], journal=restored), peer=restored_peer)
                    if (unchanged != control or rows != numbered((*start_rows, *variant, root_wait))
                            or rows[:seq - 1] != facts[:seq - 1] or rows[seq - 1] == facts[seq - 1]
                            or rows[seq - 1][1:] != root_exit or rows[-1][1:] != root_wait):
                        raise ValueError("副本修改超出原退出区间")
                    reason = "父先退仍有活子进程" if live else "父先退仍有待收子进程"
                    check_isolation(record, reason, seq, (live, zombies, writers), rows[seq:])
                    # 分别只替换看护或观察者一方，另一方及独立源仍保留完整的 7A。
                    for side in ("watch", "observation"):
                        skew = replace(original_peer, **{side: getattr(record["peer"], side)})
                        check_isolation(dict(control, peer=skew), "进程事件与源端原件冲突", seq)
                if (control["closure"].journal.events != facts or control["peer"].watch.events != facts
                        or control["peer"].observation.events != facts):
                    raise ValueError("未保留第七例原件")

            copies = tuple(map(copy_tree, variants))
            check_seventh(fault, copies)
            reject("缺少对照", check_seventh, None, copies)
            for i in range(4):
                reject("缺少对照", check_seventh, fault, copies[:i] + copies[i + 1:])
            reject("父先退仍有活子进程", check_seventh, copies[0], copies)
            reject("副本修改", check_seventh, fault, (*copies[:3], copies[0]))
            for changed_field in (dict(receipt=()), dict(requests=(("reserve", child),))):
                mixed = replace(copies[0]["closure"].journal, **changed_field)
                changed = dict(copies[0], closure=replace(copies[0]["closure"], journal=mixed))
                reject("副本修改", check_seventh, fault, (changed, *copies[1:]))
            # 后半段要有独立的原写端或收养关系。前半段虽能锁停，错误的后半段不计覆盖。
            for index, bad in ((1, (vs - 1, "write", child, "target")),
                               (3, (vs - 1, "adopt", child, (group_scope.namespace + 1, 1)))):
                variant = variants[index]
                changed = tuple(bad if row[1] in ("write", "adopt") else row for row in variant)
                extra = (linker,) if index == 1 else ()
                check_isolation(copy_tree(changed), "父先退仍有活子进程", 5 if index == 1 else 8,
                                ((child,), (), extra), None)
            continue

        # PI-3、PI-8 不给故障轨迹填候选、E、R 或接纳。分别模拟原父回收、零退出及 P 未消费。
        for empty, status in (((True, None),) if case == 2 else ((False, -2), (False, 0))):
            n = 1 if empty else 5
            left, right = local[:2 if empty else n], remote[:n]
            hs, vs = local[n].sent + 100, remote[n].sent + 100
            challenge = remote[n].request
            events = opening(right, remote[4].received + 1)
            req = CargoRequest(handle, "SIGINT", 0, group_scope.locks, reader)
            reason = "cancelled" if empty else "frontend-exit"
            events.extend(((host, hs, "stop", reason), (vm, vs, "stop", "cancelled"),
                           (vm, vs + 1, "drain", None), (host, hs + 10, "frontend", None)))
            if empty:
                events.append((vm, vs + 10, "empty", reader))
                facts, calls, absent = (), (), {}
            else:
                events.extend(((vm, vs + 2, "reserve", req), (vm, vs + 3, "enter", req),
                               (vm, vs + 4, "return", (req, 0)), (vm, vs + 8, "ready", original),
                               (vm, vs + 9, "waiting", original), (vm, vs + 10, "wait", (original, status)),
                               (vm, vs + 11, "observed", reader)))
                calls = ((req, vs + 3, vs + 4, 0),)
                facts = (*journal[:2], (3, vs + 5, "exit", child, 0), (4, vs + 6, "reap", child, original),
                         (5, vs + 7, "exit", original, status), (6, vs + 10, "reap", original, watch))
                absent = gone
            history = tuple(CargoEvent(seq, at, axis, group_scope, kind, value)
                            for seq, (axis, at, kind, value) in enumerate(events, 1))
            host_prefix = (dispatch,) if empty else (dispatch, bound)
            vm_prefix = (remote[1].sent,) if empty else (remote[1].received, remote[4].received)
            local_samples = readings(host, "control", (*host_prefix, hs, exited, accepted), fault=True)
            remote_samples = readings(vm, "tail", (*vm_prefix, vs, remote_exit, end), fault=True)
            # 交接凭据先绑定原挑战，再由独立通道记录两端的原通知及末点。
            receipt = (session, "tail", challenge, remote[n].sent, hs, vs, vs + 1, hs + 10, remote_exit,
                       exited, exited + 20, remote_exit + 100, exited + 200, end, closed, reason, ("check", "lifecycle"),
                       () if empty else ("frontend", 0, watch, reader, "client-live"))
            evidence = replace(retained, events=facts, attempts=len(facts), final=len(facts), requests=calls,
                               **synthetic_bytes(facts), overlap=overlap(remote_samples),
                               samples=remote_samples, streams=() if empty else retained.streams,
                               eof=() if empty else (vs + 9, vs + 10), receipt=receipt)
            interrupted = replace(peer, exchanges=right, stopped=vs, samples=remote_samples,
                                  handoff=("tail", remote_exit + 100, len(remote_samples), end),
                                  watch=witness(watch_proof, facts, gone=absent),
                                  observation=witness(independent, facts, gone=absent))
            failure = replace(closure, candidate=None, accepted=None, stopped=hs, journal=evidence,
                              waits=() if empty else ((original, status),),
                              terminal=(("watch", 125), ("client", 125), ("container", 125), *terminal[3:]))
            fault = dict(args, events=history, exchanges=left, peer=interrupted, closure=failure,
                         actors=() if empty else group, pairs=pairs[:6], samples=local_samples,
                         pending=(remote[n].sent, challenge, b""), finished=accepted,
                         artifact=(1,), streams=(None, None, *stream_args[1:]) if empty else streams)
            decision = verify_cargo_fault(**fault)
            if decision != (reason, "empty" if empty else "reaped", 0 if empty else 1, status, status != 0):
                raise ValueError("未核实故障命中、原退出或封闭的失败结论")
            # 观察者收到的第二停因不能改写成另一个故障，撤销与回收应由同一份原件交叉证明。
            altered_stop = tuple(replace(r, value="timeout") if r.action == "stop" and r.clock == vm else r
                                 for r in history)
            reject("原仲裁", verify_cargo_fault, **{**fault, "events": altered_stop})
            for action in ("drain", "frontend"):
                shifted = tuple(replace(r, at=r.at + 1) if r.action == action else r for r in history)
                reject("因果", verify_cargo_fault, **{**fault, "events": shifted})
            for why, changed in (
                    ("外层", dict(closure=replace(failure, terminal=terminal))),
                    ("因果", dict(closure=replace(failure, journal=replace(evidence, receipt=())))),
                    ("未答请求", dict(pending=())),
                    ("残帧", dict(pending=(remote[n].sent, challenge, b"x"))),
                    ("前缀", dict(exchanges=local)), ("收尾", dict(closure=replace(failure, accepted=accepted))),
                    ("达到截止", dict(finished=hs + 10 * SECOND))):
                reject(why, verify_cargo_fault, **{**fault, **changed})
            if not empty:
                missing_bound = readings(host, "control", (dispatch, hs, exited, accepted), fault=True)
                reject("边界补样", verify_cargo_fault, **{**fault, "samples": missing_bound})
                vm_missing = readings(vm, "tail", (remote[1].received, vs, remote_exit, end), fault=True)
                reject("边界补样", verify_cargo_fault, **{**fault, "peer": replace(
                    interrupted, samples=vm_missing, handoff=("tail", remote_exit + 100, len(vm_missing), end)),
                    "closure": replace(failure, journal=replace(
                        evidence, samples=vm_missing, overlap=overlap(vm_missing)))})
                # EOF 可先于或晚于 wait。两端必须各有原 EOF，pidfd 就绪本身不算回收。
                for ends in ((vs + 6, vs + 7), (vs + 11, vs + 9), (vs + 11, vs + 12)):
                    observation = replace(evidence, eof=ends)
                    if verify_cargo_fault(**{**fault, "closure": replace(failure, journal=observation)}) != decision:
                        raise ValueError("EOF 到达顺序影响回收")
                reject("EOF 时刻", verify_cargo_fault, **{**fault,
                       "closure": replace(failure, journal=replace(evidence, eof=(vs + 8,)))})
                reject("因果", verify_cargo_fault, **{**fault,
                       "closure": replace(failure, journal=replace(evidence, receipt=receipt[:-1]))})
                reject("原仲裁", verify_cargo_fault, **{**fault, "events": tuple(
                    replace(r, value="cancelled") if r.action == "stop" and r.clock == host else r for r in history)})
                for why, changed in (
                        ("写端", dict(peer=replace(interrupted, observation=replace(interrupted.observation,
                                                                                  writers=(child,))))),
                        ("原 Cargo wait", dict(closure=replace(failure, waits=()))),
                        ("请求", dict(closure=replace(failure, journal=replace(evidence, requests=())))),
                        ("EOF", dict(streams=(output[:-1], *stream_args)))):
                    reject(why, verify_cargo_fault, **{**fault, **changed})
                reject("撤销", verify_cargo_trace, **{**args, "closure": failure})
