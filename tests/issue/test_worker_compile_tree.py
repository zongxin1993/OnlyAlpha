from __future__ import annotations

from collections import deque
from concurrent.futures import ThreadPoolExecutor
import json
import os
import re
import select
import subprocess
import sys

from support._backend_checks import (
    OfflineProbe, ROOT, SECOND, StopAuthority, StopSession, TREE, TREE_CASES, TREE_EMPTY,
    check_probe_container, check_recovery_receipt, check_verification_locks, file_sha256,
    monitor_ns, relay_frame, source_files, stop_io, stop_observer, time_left, tree_bytes,
    tree_commands, tree_diagnostic, tree_exit_records, tree_fdinfo, tree_identity, tree_line,
    tree_memory, tree_original, tree_payload, tree_proc, tree_status, verify_recovery,
    verify_tree_samples,
)


def prepare_tree_registration(binding, record):
    """用合成的外层观察和独立的七例预期覆盖完整登记核对，禁止写入实测目录。"""
    import hashlib
    from pathlib import Path
    from support import _backend_checks as checks

    out = checks.TREE_RUN_ROOT
    if out != checks.ROOT.parent / "observations" or checks.TREE_ROOT != out.parent / "tree":
        raise ValueError("离线用例必须使用独立目录")
    out.mkdir(mode=0o700)

    def encoded(value):
        return (json.dumps(value, sort_keys=True, ensure_ascii=False) + "\n").encode()

    def save(name, value):
        with (out / (name + ".json")).open("xb") as stream:
            os.fchmod(stream.fileno(), 0o600)
            stream.write(encoded(value))

    def observation(name, args, lines):
        save(name, [1, 2, args, 0, lines, ""])

    stamp = "2026-01-01T00:00:00Z"
    prior = record["prior"]
    previous = {cid: dict(name=checks.TREE_PENDING[cid], code=125, started=stamp, finished=stamp,
                          proof="a" * 64, path=str(out / cid)) for cid in prior}
    observation("context", ["context", "inspect", "desktop-linux", "--format", "{{.Endpoints.docker.Host}}"],
                f"unix://{Path.home()}/.docker/run/docker.sock\n")
    observation("inventory", ["ps", "--all", "--no-trunc", "--filter", "label=onlyalpha.verify.batch",
                              "--format", "{{.ID}} {{.State}}"], "".join(f"{cid} exited\n" for cid in prior))
    inspect = ["inspect", "--type", "container", "--format"]
    observation("states", [*inspect, "{{.Id}} {{.Name}} {{.State.Status}} {{.State.Pid}} {{.State.ExitCode}} "
                           "{{.State.OOMKilled}} {{.RestartCount}} {{.State.StartedAt}} {{.State.FinishedAt}}", *prior],
                "".join(f"{cid} {previous[cid]['name']} exited 0 125 false 0 {stamp} {stamp}\n" for cid in prior))
    db = "".join(f"/{name} {letter * 64} running healthy {stamp} 0\n" for name, letter in zip(checks.DB_NAMES, "ab"))
    observation("databases", [*inspect, "{{.Name}} {{.Id}} {{.State.Status}} {{.State.Health.Status}} "
                              "{{.State.StartedAt}} {{.RestartCount}}", *checks.DB_NAMES], db)
    record["databases"] = hashlib.sha256(db.encode()).hexdigest()
    check = dict(prior=prior, pids=record["pids"])
    pre = dict(check=check, previous=previous, clock=3, pressure=1, disk=2**31, socket=[1, 2],
               dbsha=record["databases"], source=record["source"],
               locks=[[1, i, 2, i, str(path)] for i, path in enumerate(checks.STOP_LOCKS, 1)])
    save("precheck", pre)
    cases = ("tree_normal", "tree_queued", "tree_late", "tree_replay",
             "tree_frontend", "tree_timeout", "tree_disconnect")
    if binding["scenarios"] != list(cases):
        raise ValueError("短编译场景顺序不符")
    expected = [dict(index=i, case=name, reason="closed" if i == 1 else name, watch_exit=0 if i == 1 else 125,
                     trees=trees, observer_exit=0, arbiter_exit=0 if i == 1 else 125)
                for i, (name, trees) in enumerate(zip(cases, (1, 0, 0, 0, 1, 1, 1)), 1)]
    save("source", dict(binding=binding, check=check, expected=expected, files=2, guard="b" * 64,
                        head="c" * 40, previous=previous))
    save("registration", dict(authorization=record["authorization"], owner=record["authorization_text"],
         session=record["session"], batch=record["batch"], clock=4, source=record["source"], guard_source="b" * 64,
         binding_sha256=hashlib.sha256(encoded(binding)).hexdigest(), precheck=hashlib.sha256(encoded(pre)).hexdigest(),
         directory=str(checks.TREE_ROOT / "consumed" / record["batch"]), request_sha256=hashlib.sha256(encoded(record)).hexdigest(),
         expected=expected, bootstrap_mib=640, tree_mib=640, pairs=18, final=125,
         receivers=["tree_live", "tree_wait", "tree_stdout_eof", "tree_stderr_eof", "tree_identity", "complete"]))


def run_trees(batch, files, digest, image, databases):
    with (batch.evidence / "cases").open("x") as out:
        out.writelines(name + "\n" for name in TREE_CASES)
    completed = []
    bootstrap_ns = monitor_ns() - batch.tree_started
    time_left(batch.deadline)
    print("引导总耗时 ns", bootstrap_ns, "缓存冷热未知，无外部缓存挂载", flush=True)
    try:
        for name in TREE_CASES:
            batch.monitor.pressure.check(work=True)
            started = monitor_ns()
            case = batch.evidence / name
            case.mkdir(mode=0o700)
            probe = CompileTreeProbe(case, digest, TREE, parent=batch.evidence, scenario=name)
            probe.image, probe.cases, probe.monitor = image, batch.cases, batch.monitor
            probe.deadline = started + 60 * SECOND
            probe.cases.end = probe.deadline
            probe.registration, probe.tree_seal = batch.registration, batch.tree_seal
            probe.run_case(files, databases)
            time_left(probe.deadline)
            completed.append(name)
            print("短编译结案", name, monitor_ns() - started, flush=True)
        if (len(batch.monitor.pairs) != 18 or len(batch.monitor.objects) != 8
                or files != source_files(batch.source) or files != source_files(ROOT)
                or file_sha256(batch.evidence / "stop-watch") != image):
            raise ValueError("编译树批次不完整或工件发生变化")
        batch.monitor.report(batch.evidence)
        time_left(probe.deadline)
        print("短编译预登记结案，末例保留原退出 125", "批次总耗时 ns", monitor_ns() - batch.tree_started,
              "临时目录峰值未知", flush=True)
    finally:
        print("已结案", completed, "未结案", TREE_CASES[len(completed):], flush=True)
    raise SystemExit(125)


class CompileTreeProbe(OfflineProbe):
    """同一批冻结和双锁下的一棵树。故障后禁止新 exec。"""

    def cat(self, *paths):
        return self.run("exec", self.cid, "/bin/cat", *paths)

    def cross_check(self, link=None):
        actors, edges = tree_identity(self.observation, link)
        owner = actors[0][0]
        if owner != self.owner or link and actors[2][0] != self.session.child:
            raise ValueError("观察者与原看护或 B 句柄不符")
        ids = [actor[0] for actor in actors]
        programs = [self.image, self.image]
        if link:
            programs += [self.registration["tools"][self.compiler], self.registration["tools"]["/usr/bin/ld"]]
        for side in range(2):
            # 只排除本次 cat。两端逐个复核进程、管道及标记原件。
            data = self.cat("/sys/fs/cgroup/cgroup.procs", "/proc/self/stat",
                            *(f"/proc/{p}/stat" for p in [1, *ids]), *(f"/proc/{p}/status" for p in [1, *ids]))
            self.init = tree_proc(data, actors, self.init)
            descriptors = [(owner, self.mark, 0, None), *edges]
            facts = self.cat(*(f"/proc/{p}/fdinfo/{n}" for p, n, _, _ in descriptors))
            self.mark_inode = tree_fdinfo(facts, descriptors, self.mark_inode)
            if side:
                break
            paths = [f"/proc/{p}/exe" for p in ids]
            # 普通文件标记单独核对，绝不打开符号或输出管道。
            paths.append(f"/proc/{owner}/fd/{self.mark}")
            programs.append(self.registration["tools"]["/source/stop_watch.rs"])
            if self.run("exec", self.cid, "/usr/bin/sha256sum", *paths) != "".join(
                    f"{sha}  {path}\n" for sha, path in zip(programs, paths)).encode():
                raise ValueError("进程实物或源文件不符")
            if link:
                data = self.cat(*(f"/proc/{p}/cmdline" for p in ids[2:]))
                tree_commands(data, self.compiler, owner, link.split()[3])
            else:
                if self.cat(*(f"/proc/{p}/cmdline" for p in ids)) != b"/stop-watch\0tree\0/stop-watch\0observe-tree\0":
                    raise ValueError("观察或看护命令错误")
        self.ensure_active()

    def ensure_active(self):
        self.control.check()
        if (self.revoked or any(p.poll() is not None for p in
                                (self.attached, self.front, self.witness, self.observer, self.reader))
                or select.select([self.observe, self.cases.parent], [], [], 0)[0]):
            raise ValueError("原客户端、观察或监督端已退出")

    def start_observation(self):
        self.owner_line = tree_line(self.diag, 0, self.deadline)
        key, pid, mark = self.owner_line.split()
        self.owner, self.mark = int(pid), int(mark)
        if (key != "owner" or self.owner_line != f"owner {self.owner} {self.mark}"
                or not 1 < self.owner < 10_000_000 or not 2 < self.mark < 256):
            raise ValueError("看护或原始标记缺失")
        self.ready = tree_line(self.diag, 1, self.deadline)
        self.read_sample(self.ready, "ready")
        self.compiler = self.bootstrap_inputs(self.registration["tools"]["/source/stop_watch.rs"])
        space = self.run("exec", self.cid, "/bin/df", "-Pk", "/tmp", "/out")
        if [s.split()[1:] for s in space.splitlines()[1:]] != [
                [b"16384", b"0", b"16384", b"0%", path] for path in (b"/tmp", b"/out")]:
            raise ValueError("编译目录初态不符")
        self.read_started = monitor_ns()
        self.read_end = min(self.deadline, self.read_started + 12 * SECOND)
        self.frame_end = self.read_end
        self.read_base, command = self.request("exec", self.cid, "/stop-watch", "observe-tree")
        self.independent = self.read_base.with_suffix(".stdout")
        with self.independent.open("xb") as out, self.read_base.with_suffix(".stderr").open("xb") as err:
            self.check_command(("exec", self.cid, "/stop-watch"))
            self.reader = subprocess.Popen(command, env=self.env, cwd=self.evidence, stdin=subprocess.DEVNULL,
                                           stdout=out, stderr=err)
        self.observation = tree_line(self.independent, 0, self.read_end)
        handshake = monitor_ns()
        if self.observation.split()[-1] != mark:
            raise ValueError("观察者所见标记与看护不符")
        self.init = self.mark_inode = self.link = None
        self.cross_check()
        self.memory()
        print("观察握手与身份核对 ns", self.scenario, self.read_started, handshake, monitor_ns(), flush=True)

    def read_sample(self, line, stage):
        start = monitor_ns()
        raw = tree_memory(line, stage)
        row = self.monitor.pressure.record(self.cid, self.limit, raw, final=stage == "exit")
        self.monitor.cgroup.append((start, monitor_ns()))
        print("进程树采样", stage, row, flush=True)

    def reader_exit(self):
        # 异常收尾与异步读回可能同时到达。只认领一次，原句柄确认后才记完成。
        with self.index_lock:
            if getattr(self, "reader_claimed", False):
                return
            self.reader_claimed = True
        code = self.reader.wait(timeout=min(8, time_left(self.read_end)))
        with self.read_base.with_suffix(".exit").open("x") as output:
            print(monitor_ns(), self.reader.pid, code, file=output)
        self.reader_done = True
        print("独立观察区间 ns", self.scenario, self.read_started, monitor_ns(), flush=True)
        time_left(self.read_end)
        if code or self.read_base.with_suffix(".stderr").stat().st_size:
            raise ValueError("原独立观察者异常退出")

    def claim(self, live):
        actors, _ = tree_identity(self.observation, self.link)
        return dict(kind=TREE, case=self.scenario, observer=self.observation, link=self.link, cid=self.cid,
                    binding=self.service["environment"]["OA_TREE_BINDING"], live=live, reaped=not live,
                    rust=list(actors[2]) if self.link else None, ld=list(actors[3]) if self.link else None)

    def barrier(self):
        started = monitor_ns()
        self.link = tree_line(self.independent, 1, self.read_end)
        if tree_line(self.diag, 5, self.read_end) != self.link:
            raise ValueError("链接器独立在场证据不一致")
        self.mem_link = tree_line(self.diag, 6, self.read_end)
        self.read_sample(self.mem_link, "link")
        self.cross_check(self.link)
        if self.scenario == "tree_normal":
            claim = self.claim(True)
            self.early_receiver = check_recovery_receipt(self, "early", claim, dict(claim, reaped=True), "tree_live")
            self.cross_check(self.link)
        time_left(self.read_end)
        print("链接屏障区间 ns", self.scenario, started, monitor_ns(), flush=True)
        return monitor_ns()

    def read_target(self):
        self.reader_exit()
        tree_line(self.diag, 12, self.read_end)
        self.diagnostics(0, before_read=True)
        time_left(self.read_end)
        # 只余 init 与看护。此时编译已结束，保持心跳直到工件隔离封存。
        self.frame_end = self.deadline
        for step in range(2):
            snapshot = self.cat("/sys/fs/cgroup/cgroup.procs", "/proc/self/stat",
                                "/proc/1/stat", f"/proc/{self.owner}/stat", "/proc/1/status",
                                f"/proc/{self.owner}/status")
            tree_proc(snapshot, [tree_status(self.observation.split()[2])], self.init)
            if not step:
                raw, digest = self.read_artifact("tree-probe")
        self.control.check()
        self.check_dispatch(work=True)
        artifact = self.evidence / "tree-probe"
        with artifact.open("xb") as output:
            output.write(raw)
        artifact.chmod(0o400)
        if raw != artifact.read_bytes():
            raise ValueError("诊断产物隔离读回异常")
        print("隔离诊断产物", self.cid, digest, len(raw), flush=True)
        return digest

    def exchange_tree(self, trace, pool):
        session = self.session = StopSession(self.service["environment"]["OA_TREE_BINDING"], self.cid, tree=True)
        session.owner = self.owner
        task, front, scenario = self.attached, self.front, self.scenario
        end = self.read_end

        def record(kind, raw):
            print(monitor_ns(), kind, raw.hex(), file=trace, flush=True)

        def send(raw):
            if (session.stopped and raw[5:6] != b"X") or monitor_ns() >= session.deadline:
                raise TimeoutError("本地已锁停")
            self.control.check()
            if self.revoked or self.observer.poll() is not None or self.witness.poll() is not None:
                raise ValueError("监督端异常或已经撤权")
            stop_io(task.stdin, min(session.deadline, end), relay_frame(
                raw, min(session.deadline, end), None, record, self.control.check), permit=self.permit_frame)
            record("out", raw)

        def reject():
            session.stopped = True
            self.control.reject(scenario, end)
            self.revoked = True
            self.trigger = scenario
            record("reject", scenario.encode())

        send(session.initial)
        live = artifact = previous = None
        while not session.recovered:
            deadline = min(session.deadline, end)
            raw = stop_io(task.stdout, deadline)
            record("in", raw)
            action = session.accept(relay_frame(raw, deadline, None, record, self.control.check))
            if session.owner != self.owner or self.observer.poll() is not None or self.witness.poll() is not None:
                raise ValueError("控制帧与原看护不符或观察失联")
            if not session.released:
                self.ensure_active()
            elif front.poll() is not None or self.control.port.fileno() < 0:
                raise ValueError("收尾时原前端或监督端已失联")
            self.control_step(action, deadline)
            decision = action
            if action == b"A" and scenario == "tree_queued":
                send(session.reply(b"X"))
                session.delivered()
                reject()
                return
            if action == b"C" and scenario == "tree_late":
                candidate = session.reply(action)
                if tree_line(self.diag, 3, end) != "expired C" or monitor_ns() < deadline:
                    raise ValueError("原 C 请求未到期")
                session.stopped = True
                try:
                    send(candidate)
                except TimeoutError:
                    record("blocked", candidate)
                    reject()
                    return
                raise ValueError("迟到应答漏拦截")
            if action == b"C" and scenario == "tree_replay":
                if previous[5:6] != b"A":
                    raise ValueError("缺少原 A 应答")
                send(previous)
                reject()
                return
            if action == b"B":
                self.mem_bound = tree_line(self.diag, 4, deadline)
                self.read_sample(self.mem_bound, "bound")
                time_left(deadline)
            if action == b"T":
                if live is None:
                    live = self.barrier_job = pool.submit(self.background, "barrier", self.barrier)
                trigger = live.done() and not session.released
                if trigger:
                    self.barrier_at = live.result()
                    record("barrier", str(self.barrier_at).encode())
                    self.ensure_active()
                if trigger and scenario != "tree_normal":
                    if scenario == "tree_frontend":
                        front.stdin.close()
                        if front.wait(timeout=min(1, time_left(deadline))) or task.poll() is not None:
                            raise ValueError("前端未先退")
                        event = tree_line(self.evidence / "observer.log", 6, deadline)
                        if json.loads(event)[1:] != ["exit", front.pid]:
                            raise ValueError("前端独立退出通知不符")
                    elif scenario == "tree_timeout":
                        cutoff = monitor_ns() + SECOND
                        if cutoff >= deadline:
                            raise TimeoutError("前端剩余预算不足")
                        front.stdin.write(raw[:1])
                        front.stdin.flush()
                        if (not select.select([front.stdout], [], [], time_left(cutoff))[0]
                                or front.stdout.read(1) != raw[:1]
                                or select.select([front.stdout], [], [], time_left(cutoff))[0]
                                or monitor_ns() < cutoff or front.poll() is not None):
                            raise ValueError("未命中前端原请求超时")
                        self.front_cutoff = cutoff
                        record("timeout", str(cutoff).encode())
                    elif scenario != "tree_disconnect":
                        raise ValueError("错误的在途故障场景")
                    if task.poll() is not None or self.reader.poll() is not None:
                        raise ValueError("原在途连接已断")
                    if scenario == "tree_disconnect":
                        task.stdin.close()
                        task.stdout.close()
                    reject()
                    task.stdin.close()
                    time_left(deadline)
                    return
                front.stdin.write(raw)
                front.stdin.flush()
                if not select.select([front.stdout], [], [], time_left(deadline))[0] or front.stdout.read(len(raw)) != raw:
                    raise ValueError("未取得前端原始回显")
                if trigger:
                    decision = b"F"
                elif session.released and artifact is not None and artifact.done():
                    artifact.result()
                    decision = b"D"
            if action == b"R":
                self.memory()
            previous = session.reply(decision)
            send(previous)
            session.delivered()
            if decision == b"F":
                end = self.deadline
                artifact = self.artifact_job = pool.submit(self.background, "artifact", self.read_target)
        if scenario != "tree_normal" or artifact is None or not artifact.result():
            raise ValueError("提前闭合或缺少输出")

    def diagnostics(self, code, *, before_read=False):
        diagnostic, watch = tree_original(self.diag, 16384)
        independent, reader = tree_original(self.independent, 16384)
        raw = dict(diagnostic=diagnostic, independent=independent)
        clear, samples, times = tree_exit_records(self.scenario, self.observation, self.link, **raw,
                                                  before_read=before_read)
        if (code != (0 if self.scenario == "tree_normal" else 125)
                or raw["diagnostic"].split(b"\n", 1)[0].decode("ascii") != self.owner_line
                or samples["ready"] != self.ready or not self.reader_done or self.reader.returncode != 0):
            raise ValueError("看护、观察原句柄或退出阶段不符")
        if times is None:
            if self.session.child:
                raise ValueError("出现未登记子进程")
        elif (self.session.child != tree_status(self.link.split()[1])[0]
              or samples["bound"] != self.mem_bound or samples["link"] != self.mem_link):
            raise ValueError("原 B 句柄或编译采样不符")
        if before_read:
            verify_tree_samples(samples, normal=True)
            self.before_read = watch[:2], diagnostic, reader
            return clear
        if self.scenario == "tree_normal":
            prefix = diagnostic.rsplit(b"\n", 3)[0] + b"\n"
            if self.before_read != (watch[:2], prefix, reader):
                raise ValueError("工件读取前后的退出原文不同")
        if times:
            print("编译与收尾 ns", self.scenario, *times, flush=True)
        self.read_sample(samples["exit"], "exit")
        self.exit_stamps = dict(diagnostic=watch, independent=reader)
        return clear

    def verify_frames(self, frames, decisions):
        # 独立从留存字节按序重建单次许可。绝不向运行中的连接回放。
        rows = [line.split() for line in frames.decode("ascii").splitlines()]
        times = [int(t) for t, _, _ in rows]
        if not times or times[0] <= 0 or times != sorted(times) or times[-1] > monitor_ns():
            raise ValueError("帧时间回退或缺失")
        start = times[0]
        for (stamp, kind, value), at in zip(rows, times):
            if bytes.fromhex(value).hex() != value or str(at) != stamp:
                raise ValueError("原始帧编码不规范")
            if kind == "blocked":
                if self.scenario != "tree_late" or at - start < 2 * SECOND:
                    raise ValueError("晚到候选未等到原截止")
            elif kind not in ("reject", "timeout") and at - start >= 2 * SECOND:
                raise ValueError("原控制帧已超期")
            if kind == "out":
                start = at
        stream = deque((kind, bytes.fromhex(value)) for _, kind, value in rows)
        session = StopSession(self.service["environment"]["OA_TREE_BINDING"], self.cid, tree=True)
        session.session = self.session.session
        session.owner = self.owner
        if stream.popleft() != ("out", self.session.initial):
            raise ValueError("控制首帧错绑")
        beats, sent, previous = 0, [], None
        while stream:
            kind, raw = stream.popleft()
            if kind != "in":
                raise ValueError("未登记的控制转移")
            action = session.accept(raw)
            sent.append(action)
            choice = action
            if action == b"T":
                beats += 1
                if stream and stream[0][0] == "barrier":
                    if session.released or stream.popleft()[1] != str(self.barrier_at).encode():
                        raise ValueError("屏障触发重复或未证实")
                    if self.scenario == "tree_normal":
                        choice = b"F"
                    else:
                        if self.scenario == "tree_timeout":
                            if stream.popleft() != ("timeout", str(self.front_cutoff).encode()):
                                raise ValueError("前端超时未证实")
                        break
                elif session.released and stream and stream[0][1][5:6] == b"D":
                    choice = b"D"
            if action == b"A" and self.scenario == "tree_queued":
                choice = b"X"
            if action == b"C" and self.scenario in ("tree_late", "tree_replay"):
                expected = ("out", previous) if self.scenario == "tree_replay" else ("blocked", session.reply(action))
                if stream.popleft() != expected:
                    raise ValueError("重放或晚到候选不是原应答")
                break
            previous = session.reply(choice)
            if stream.popleft() != ("out", previous):
                raise ValueError("丢失原应答或应答被替换")
            session.delivered()
            if choice == b"X":
                break
        normal = self.scenario == "tree_normal"
        if (list(stream) != ([] if normal else [("reject", self.scenario.encode())])
                or session.recovered != normal or session.child != self.session.child
                or session.owner != self.owner or session.seen != self.session.seen
                or (beats == 0) != (self.scenario in TREE_EMPTY)):
            raise ValueError("故障位置、心跳、后继或原始身份不符")
        proof = StopAuthority()
        kinds = []
        for line in decisions.splitlines():
            record = tree_payload(line)
            proof.decide(record)
            if record[2] != self.cid:
                raise ValueError("仲裁错绑")
            kinds.append(record[0])
        if kinds != ["start", *("dispatch" if a == b"P" else "beat" for a in sent), *(["closed"] if normal else [])]:
            raise ValueError("仲裁与控制原文不符")

    def receive(self, clear, code, info):
        paths = dict(frames=self.evidence / "frames", diagnostic=self.diag, independent=self.independent,
                     authority=self.evidence / "supervisor.exit", host=self.evidence / "observer.log",
                     decisions=self.evidence / "decisions")

        def read():
            result = {k: tree_original(path, 131072 if k in ("frames", "decisions") else 16384)
                      for k, path in paths.items()}
            if any(not data.endswith(b"\n") for data, _ in result.values()):
                raise ValueError("编译树原件被截断")
            return result

        snapshot = read()
        if any(snapshot[k][1] != stamp for k, stamp in self.exit_stamps.items()):
            raise ValueError("收尾与接收之间原文变更")
        original = {k: data for k, (data, _) in snapshot.items()}
        pid, exit_code, _, reason, count = original["authority"].decode().split()
        host = original["host"]
        rows = [tree_payload(line) for line in host.splitlines()]
        binding = self.service["environment"]["OA_TREE_BINDING"]
        expected_exits = [self.attached.pid, self.cases.pid]
        if self.scenario == "tree_frontend":
            expected_exits.append(self.front.pid)
        if (int(pid) != self.cases.pid or int(exit_code) != code or reason != (self.scenario if code else "closed")
                or sorted(row[1:] for row in rows[6:-1]) != [["exit", p] for p in sorted(expected_exits)]
                or rows[-1][2:] != [0, f"{self.cid} exited 0 {code} false 0\n", "", sorted(expected_exits)]
                or int(count) != self.control.seq or rows[5] != [self.cid, binding]
                or [row[1] for row in rows[:5]] != [os.getpid(), self.cases.pid, self.attached.pid,
                                                   self.front.pid, self.witness.pid]
                or self.trigger != (self.scenario if code else None) or self.revoked != bool(code)
                or self.session.recovered != (not code) or not self.reader_done or self.observer.returncode):
            raise ValueError("原监督、客户端或按因退出未证明")

        def receipt(stage, actual, received, expected):
            if read() != snapshot:
                raise ValueError("接收前原件变更")
            try:
                check_recovery_receipt(self, stage, actual, received, expected)
            finally:
                if read() != snapshot:
                    raise ValueError("接收返回时原件变更")

        self.verify_frames(original["frames"], original["decisions"])
        empty = self.scenario in TREE_EMPTY
        actual = dict(self.claim(False), clear=clear, trigger=self.trigger, closed=True,
                      exits=[self.attached.returncode, info["State"]["ExitCode"], int(exit_code),
                             self.reader.returncode, self.observer.returncode],
                      wait=None if empty else [self.session.child, 0], stdout_eof=not empty, stderr_eof=not empty,
                      records={k: [len(data), stamp[-1]] for k, (data, stamp) in snapshot.items()},
                      originals={k: original[k].decode("ascii") for k in self.exit_stamps})
        if not code:
            early, reported = tree_payload(tree_original(self.evidence / "early", 32768)[0])
            early_exit = tree_payload(tree_original(self.evidence / "early.exit", 1024)[0])
            if (early != self.claim(True) or verify_recovery(early, reported) != "tree_live"
                    or early_exit != [self.early_receiver, 125, "tree_live\n", ""]):
                raise ValueError("在场早报与原进程树不一致")
            for key, reason in (("wait", "tree_wait"), ("stdout_eof", "tree_stdout_eof"),
                                ("stderr_eof", "tree_stderr_eof"), ("ld", "tree_identity")):
                changed = actual.copy()
                if key == "ld":
                    changed[key] = actual["rust"]
                else:
                    del changed[key]
                receipt(reason, actual, changed, reason)
        receipt("complete", actual, actual, "complete")

    def failure(self, stage, error):
        # 本地只记固定阶段、顺序和数值。先锁停，原句柄全部收尾后才打印。
        self.monitor.pressure.stop("编译树监督中断")
        reason = ("eof" if isinstance(error, EOFError) else
                  "timeout" if isinstance(error, (TimeoutError, subprocess.TimeoutExpired)) else
                  "io" if isinstance(error, OSError) else "invalid")
        self.failures.append((monitor_ns(), stage, reason, getattr(error, "errno", None) or 0))

    def background(self, stage, action):
        try:
            return action()
        except BaseException as error:
            self.failure(stage, error)
            raise

    def close_tree(self, base, task):
        # 某一条原管道关闭失败，也必须等待原客户端并核对另一路及观察者。
        errors = []

        def collect(stage, action):
            try:
                return action()
            except BaseException as error:
                self.failure(stage, error)
                errors.append(error)
                return None

        collect("stdin", task.stdin.close)
        code = collect("client", lambda: task.wait(timeout=min(8, time_left(self.deadline))))
        rest = None
        status = "UNKNOWN" if code is None else str(code)
        collect("client_log", lambda: base.with_suffix(".exit").write_text(f"{monitor_ns()} {task.pid} {status}\n"))
        if code is not None:
            rest = b"" if task.stdout.closed else collect("stdout", lambda: task.stdout.read(4097))
            if rest is not None:
                collect("stdout_log", lambda: base.with_suffix(".stdout").write_bytes(rest))
        collect("close", task.stdout.close)
        if self.reader is not None and not self.reader_done:
            collect("reader", self.reader_exit)
        if errors:
            raise errors[0]
        if code is None or rest is None:
            raise ValueError("缺少原客户端退出或输出记录")
        return code, rest

    def run_case(self, files, databases):
        self.failures = deque()
        self.barrier_job = self.artifact_job = None
        try:
            self.run_tree(files, databases)
        except BaseException as error:
            self.failure("case", error)
            # 线程池此时已退出。只取原任务及原文件，不发起任何后续动作。
            for name, job in (("barrier", self.barrier_job), ("artifact", self.artifact_job)):
                if job is not None:
                    print("原任务", name, "failed" if job.exception() else "done", file=sys.stderr)
            for name in ("attached", "reader", "observer"):
                child = getattr(self, name, None)
                if child is not None:
                    print("原句柄", name, child.pid, child.returncode, file=sys.stderr)
            for name, path in (("diagnostic", getattr(self, "diag", None)),
                               ("independent", getattr(self, "independent", None))):
                if path is None:
                    continue
                try:
                    data = tree_bytes(path)
                    # 只复述看护写出的固定来源、角色、阶段及数字，不转印任意日志内容。
                    for line in data.split(b"\n"):
                        match = re.fullmatch(rb"fault (watch|cleanup|finish|observer) "
                                             rb"(current|link_fd|stat|inventory|residual|fd|marker|deadline) "
                                             rb"(rustc|ld|init|observer|owner|-) ([0-9]{1,10}) [0-9]{1,3} "
                                             rb"([0-9]{1,10}):[0-9]{1,10}:[0-9]{1,10}:[0-9]{1,20}", line)
                        if match:
                            source, phase, role, errno, pid = match.groups()
                            print("原退出故障", name, source.decode(), phase.decode(), role.decode(), int(pid),
                                  int(errno), file=sys.stderr)
                    if name == "diagnostic":
                        tree_diagnostic(data, self.scenario in TREE_EMPTY)
                    elif any(s.startswith(b"fault ") for s in data.splitlines()):
                        raise ValueError("独立观察失败")
                except (OSError, ValueError) as fault:
                    self.failure(name, fault)
            for failure in sorted(self.failures, key=lambda item: item[0]):
                print("编译树未决", *failure, file=sys.stderr, flush=True)
            raise

    def run_tree(self, files, databases):
        self.revoked = self.reader_done = False
        self.trigger = self.reader = None
        self.prepare(files)
        if self.database_identity() != databases or file_sha256(self.source.parent / "stop-watch") != self.image:
            raise ValueError("编译树准备期间工件或原两库变更")
        self.control = self.cases.begin()
        self.create()
        expected = 0 if self.scenario == "tree_normal" else 125
        with stop_observer(self) as observer, (self.evidence / "frames").open("x") as trace:
            self.observer = observer
            base, command = self.request("start", "--attach", "--interactive", self.cid)
            self.diag = base.with_suffix(".stderr")
            with self.diag.open("xb") as err, ThreadPoolExecutor(max_workers=1) as pool:
                self.check_command(("start",))
                task = self.attached = subprocess.Popen(command, env=self.env, cwd=self.evidence, stderr=err,
                                                        stdout=subprocess.PIPE, stdin=subprocess.PIPE, bufsize=0)
                try:
                    self.confirm_start(task)
                    self.start_observation()
                    self.exchange_tree(trace, pool)
                except BaseException as error:
                    self.failure("control", error)
                    raise
                finally:
                    code, rest = self.close_tree(base, task)
            self.frame_end = None
            if code != expected or rest or (self.front.poll() is not None) != (self.scenario == "tree_frontend"):
                raise ValueError("原始退出、后继计数或前端状态异常")
            info, = json.loads(self.run("inspect", "--type", "container", self.cid))
            check_probe_container(info, self.cid, self.name, self.service, "exited", exit_code=expected)
            if info["State"]["Pid"] != 0:
                raise ValueError("退出后存在原 PID")
            clear = self.diagnostics(code)
        check_verification_locks()
        self.check_budget(databases)
        self.receive(clear, code, info)
        if self.scenario != TREE_CASES[-1] and self.run("rm", self.cid).strip().decode() != self.cid:
            raise ValueError("本例原对象释放未确认")
        time_left(self.deadline)
