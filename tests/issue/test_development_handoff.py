from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import tempfile
import threading

from support._backend_checks import (
    HANDOFF_FILES, check_handoff, preparation_directory, write_development_handoff,
)


def check_development_handoff():
    """仅使用临时目录及合成交接，不读取登录，不调用 Docker 或签发程序。"""
    from unittest.mock import patch

    def refused(fn, *args):
        try:
            fn(*args)
        except (OSError, ValueError):
            return
        raise ValueError("本机交接反例意外放行")

    with tempfile.TemporaryDirectory() as directory, patch.object(Path, "home", return_value=Path(directory).resolve()):
        root = Path.home() / ".config/onlyalpha/dev-33/current/storage"
        root.parent.mkdir(mode=0o700, parents=True)
        root.mkdir(mode=0o700)
        lane = root / "diagnostics"
        lane.mkdir(mode=0o700)
        batch = lane / "local"
        batch.mkdir(mode=0o700)
        artifacts = Path.home() / "artifacts"
        artifacts.mkdir(mode=0o700)
        records = {name: name.encode() for name in HANDOFF_FILES}
        for name, raw in records.items():
            (artifacts / name).write_bytes(raw)
            (artifacts / name).chmod(0o400)

        def write(purpose="admission", originals=records):
            write_development_handoff("diagnostics", "local", purpose, artifacts, originals)

        for purpose in ("admission", "queue", "process"):
            (batch / purpose).mkdir(mode=0o700)
        (batch / "spot").symlink_to(batch / "queue", target_is_directory=True)
        refused(write, "spot")
        refused(write, "../local/queue")
        refused(preparation_directory, "diagnostics", "../local", "queue")
        refused(preparation_directory, "formal", "local", "process")
        refused(write, "queue", {})
        refused(write, "queue", {**records, "extra": b"x"})
        refused(write, "queue", {**records, HANDOFF_FILES[0]: b"changed"})
        if (batch / "queue/approved").exists():
            raise ValueError("未通过原件核查却创建了交接目录")

        # 在第二件持久化时中断。保留原目录，下一次不得自动补齐。
        with patch.object(os, "fsync", side_effect=[None, OSError("interrupted")]):
            refused(write, "queue")
        partial = batch / "queue/approved"
        refused(write, "queue")
        if {p.name for p in partial.iterdir()} != set(HANDOFF_FILES[:2]) or (lane / "allocation").exists():
            raise ValueError("未决交接被覆盖、补写或启用")

        barrier = threading.Barrier(2, timeout=5)

        def compete():
            barrier.wait()
            try:
                write()
            except FileExistsError:
                return False
            return True

        with ThreadPoolExecutor(max_workers=2) as workers:
            futures = [workers.submit(compete) for _ in range(2)]
            if sum(task.result() for task in futures) != 1:
                raise ValueError("同一配对应当只有一个交接写入者")
        approved = batch / "admission/approved"
        check_handoff(approved, artifacts, records)
        refused(write)
        refused(check_handoff, artifacts, artifacts)
        (approved / "extra").touch()
        refused(check_handoff, approved, artifacts)
        (approved / "extra").unlink()
        name = HANDOFF_FILES[0]
        (approved / name).unlink()
        refused(check_handoff, approved, artifacts)
        (approved / name).hardlink_to(artifacts / name)
        refused(check_handoff, approved, artifacts)
        (approved / name).unlink()
        (approved / name).symlink_to(artifacts / name)
        refused(check_handoff, approved, artifacts)
        (approved / name).unlink()
        (approved / name).write_bytes(b"wrong")
        (approved / name).chmod(0o400)
        refused(check_handoff, approved, artifacts)
        (lane / "allocation").write_bytes(b"local\n")
        (lane / "allocation").chmod(0o400)
        refused(write, "process")
        extra = batch / ".completion.preparing"
        extra.mkdir(mode=0o700)
        write("completion")
        check_handoff(extra / "approved", artifacts, records)
        if (batch / "completion").exists():
            raise ValueError("自动交接不能直接公布新增用途")
