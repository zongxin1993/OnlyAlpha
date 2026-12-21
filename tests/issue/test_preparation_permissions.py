from __future__ import annotations

from .offline import reject
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
import hashlib
import stat
import sys
import tempfile

from support._backend_checks import (
    Case, PREPARATION, PreparationContext, RECHECK, role_record,
)


def check_preparation_permissions():
    # 交接前只收紧本轮创建且摘要相符的私有文件。交接后拒绝再放宽。
    with tempfile.TemporaryDirectory() as root, patch.object(sys, "platform", "darwin"):
        context = PreparationContext(SimpleNamespace(path=Path(root).resolve() / "progress.jsonl"))
        data = b'{"sample":1}'
        digest = hashlib.sha256(data).hexdigest()
        name = context.directory.name
        context.environment(PREPARATION, {})
        path = context.directory / f"{digest}.json"
        path.write_bytes(b"wrong")
        path.chmod(0o600)
        created = Case("linux", "admission", PREPARATION)
        facts = [f"preparation created {name} {digest}"]
        reject("摘要", context.confirm, created, facts)
        if stat.S_IMODE(path.stat().st_mode) != 0o600:
            raise ValueError("错误摘要不得触发封存")
        path.write_bytes(data)
        path.chmod(0o640)
        reject("权限", context.confirm, created, facts)
        path.chmod(0o600)
        context.confirm(created, facts)
        if role_record(path) != data:
            raise ValueError("交接封存改变了原文")
        path.chmod(0o600)
        reject("权限", context.environment, RECHECK, {})
        path.chmod(0o400)
        path.unlink()
        path.symlink_to(context.directory.parent / "other")
        reject("类型", context.read, seal=True)
