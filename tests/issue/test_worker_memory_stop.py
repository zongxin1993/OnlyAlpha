from __future__ import annotations

from contextlib import ExitStack
from contextlib import closing
from pathlib import Path
from uuid import uuid4
import hashlib
import os
import select
import socket
import struct
import subprocess
import sys
import tempfile

from support._backend_checks import (
    Progress, ROOT, SECOND, inspect_output, libtest_threads, monitor_ns, named_result,
    require_group_exit, test_environment,
)


STOP_SCENARIOS = (
    "wrong_binding", "late_grant", "queued", "normal", "front_exit", "broken", "missed",
    "paused", "refuse", "replay", "reconnect", "log_failure",
)


def read_control(stream, size):
    deadline = monitor_ns() + 3 * SECOND
    data = bytearray()
    while len(data) < size:
        remaining = deadline - monitor_ns()
        if remaining <= 0:
            raise TimeoutError("停验专项缺少看护请求")
        stream.settimeout(remaining / SECOND)
        chunk = stream.recv(size - len(data))
        if not chunk:
            raise ValueError("停验专项请求被截断")
        data.extend(chunk)
    return bytes(data)


def observe_owned_child(exits, pid, leader):
    if pid <= 1 or pid == leader:
        raise ValueError("停验专项未给出原子进程")
    event = select.kevent(pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD,
                          fflags=select.KQ_NOTE_EXIT)
    exits.control([event], 0, 0)
    owner = inspect_output(["/bin/ps", "-o", "ppid=,pgid=,uid=", "-p", str(pid)], text=True, timeout=1)
    if list(map(int, owner.split())) != [leader, leader, os.geteuid()] or exits.control(None, 1, 0):
        raise ValueError("停验专项子进程不归原测试进程所有")


def stop_exchange(stream, exits, scenario, identity, leader, progress, item, front):
    # 只应答当前序号和随机挑战。通道只允许登记一次无业务启动，心跳不携带授权。
    version, uid = struct.unpack_from("=II", stream.getsockopt(0, socket.LOCAL_PEERCRED, 128))
    if (version, uid, stream.getsockopt(0, 2), os.getpgid(leader)) != (0, os.geteuid(), leader, leader):
        raise ValueError("看护对端不是原 libtest")
    binding = hashlib.sha256(identity.encode()).digest()
    if read_control(stream, 32) != binding:
        raise ValueError("看护批次或工件不符")
    previous = None
    child = 0
    granted = False
    beats = 0
    for seq in range(32):
        request = read_control(stream, 25)
        kind, number, pid = struct.unpack_from(">cII", request)
        if number != seq or (seq == 0) != (kind == b"H") or (kind != b"B" and pid != child):
            raise ValueError("看护请求错序或子进程漂移")
        if kind == b"H":
            if scenario == "wrong_binding":
                binding = hashlib.sha256((identity + " other").encode()).digest()
            stream.sendall(request[:9] + hashlib.sha256(binding + request).digest()[:16])
            if scenario == "wrong_binding":
                break
            continue
        elif kind == b"P" and not granted and not child:
            if scenario == "late_grant":
                break
            if scenario == "front_exit":
                front.stdin.write(request)
                front.stdin.flush()
                if not select.select([front.stdout], [], [], 1)[0] or front.stdout.read(25) != request:
                    raise ValueError("前端未转交原请求")
            granted = True
            progress.write("permit", item, scenario=scenario, seq=seq)
            progress.require()
        elif kind == b"B" and granted and not child and scenario != "queued":
            observe_owned_child(exits, pid, leader)
            child = pid
            progress.write("bound", item, scenario=scenario, child=pid)
            progress.require()
            if scenario == "front_exit":
                front.stdin.close()
                if front.wait(timeout=1) != 0 or exits.control(None, 1, 0):
                    raise ValueError("未观察到前端先退且子进程仍在")
                progress.write("front_exit", item, scenario=scenario, pid=front.pid)
                break
        elif kind == b"T" and granted:
            if scenario == "queued":
                break
            if child:
                beats += 1
                if scenario != "normal" or beats == 2:
                    break
        else:
            raise ValueError("看护未按就绪、唯一许可、原进程顺序登记")
        stream.sendall(request)
        previous = request
    else:
        raise ValueError("未观察到预期停验边界")

    if scenario not in ("wrong_binding", "late_grant", "queued") and (not child or not granted):
        raise ValueError("未观察到在途进程")
    progress.write("revoke", item, scenario=scenario, seq=seq, child=child, beats=beats)
    progress.require()
    if scenario == "log_failure":
        print("受控反例开始，关闭独立进度流以验证缺证拒绝", file=sys.stderr, flush=True)
        failed = Progress("无业务收尾故障")
        failed.stream.close()
        failed.finish(0, 1, 1)
        try:
            failed.require()
        except ValueError:
            progress.write("log_failure", item, scenario=scenario, accepted=False)
            progress.require()
            print("受控反例结束，已拒绝缺证结果", file=sys.stderr, flush=True)
        else:
            raise ValueError("收尾日志失败被接纳")
    if scenario == "broken":
        stream.shutdown(socket.SHUT_WR)
    elif scenario == "replay":
        stream.sendall(previous)
    elif scenario in ("late_grant", "missed"):
        # 保持连接，直到看护自己宣布超时。迟到的原帧不能恢复许可。
        if read_control(stream, 1) != b"!":
            raise ValueError("超时后继续派发")
        stream.sendall(request)
    elif scenario != "wrong_binding":
        stream.sendall(b"X" + request[1:])
    if child:
        events = exits.control(None, 1, 5)
        if (len(events) != 1 or events[0].ident != child or events[0].flags & select.KQ_EV_ERROR
                or not events[0].fflags & select.KQ_NOTE_EXIT):
            raise ValueError("缺少原子进程退出通知")
        progress.write("child_exit", item, scenario=scenario, child=child)
        progress.require()
    if read_control(stream, 5) != struct.pack(">cI", b"R", child) or stream.recv(1):
        raise ValueError("撤销后继续派发或缺少原回收确认")
    return child


def memory_stop_case(host, item, progress):
    """独立会话，无凭据。先关许可端，等待原所有者排空，再核对逐例回收记录。"""
    progress.write("start", item)
    progress.require()
    batch = str(uuid4())
    with tempfile.TemporaryDirectory(prefix="oa-stop-", dir="/private/tmp") as directory, \
            tempfile.TemporaryFile(dir=directory) as stdout, tempfile.TemporaryFile(dir=directory) as stderr:
        root = Path(directory)
        root.chmod(0o700)
        nonce = os.urandom(16).hex()
        env = dict(test_environment(), OA_STOP_DIR=directory, OA_STOP_BATCH=batch, OA_STOP_NONCE=nonce,
                   OA_STOP_PARENT=str(os.getpid()), OA_STOP_TARGET=host.identity[-1])
        args = [str(host.path), *libtest_threads(env, default=1), "--exact", item.name,
                "--format", "pretty", "--color", "never"]
        observations = []
        with ExitStack() as stack:
            listeners = {}
            for scenario in STOP_SCENARIOS:
                listener = stack.enter_context(socket.socket(socket.AF_UNIX))
                listener.bind(str(root / scenario))
                listener.listen(1)
                listener.settimeout(30 if not listeners else 5)
                listeners[scenario] = listener
            front = stack.enter_context(subprocess.Popen(
                ["/bin/cat"], env={}, cwd="/", stdin=subprocess.PIPE, stdout=subprocess.PIPE))
            bystander = stack.enter_context(subprocess.Popen(
                ["/bin/cat"], env={}, cwd="/", stdin=subprocess.PIPE, stdout=subprocess.PIPE))
            task = subprocess.Popen(args, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                    stdout=stdout, stderr=stderr, start_new_session=True)
            try:
                for scenario, listener in listeners.items():
                    with listener.accept()[0] as stream, closing(select.kqueue()) as exits:
                        listener.close()
                        (root / scenario).unlink()
                        identity = f"{item.name} {batch} {nonce} {os.getpid()} {task.pid} {host.identity[-1]} {scenario}"
                        pid = stop_exchange(stream, exits, scenario, identity, task.pid, progress, item, front)
                        observations.append(f"ONLYALPHA_TEST stopped {scenario} {pid}")
                        if bystander.poll() is not None:
                            raise ValueError("停验波及旁观进程")
                bystander.stdin.close()
                if bystander.wait(timeout=2) != 0:
                    raise ValueError("旁观进程收尾异常")
                progress.write("bystander_exit", item, pid=bystander.pid)
            finally:
                for listener in listeners.values():
                    listener.close()
                try:
                    task.wait(timeout=10)
                    require_group_exit(task)
                finally:
                    stdout.seek(0)
                    stderr.seek(0)
                    output = stdout.read().decode(errors="replace")
                    records = stderr.read().decode(errors="replace")
                    print(output, end="", flush=True)
                    print(records, file=sys.stderr, end="", flush=True)
                    progress.write("exit", item, code=task.returncode)
        if named_result(output, task.returncode, {item.name}, host.found):
            raise subprocess.CalledProcessError(task.returncode or 1, args)
        if records.splitlines() != observations:
            raise ValueError("看护回收记录缺失、错绑或包含其他工作")
