from __future__ import annotations

from pathlib import Path
import hashlib
import io
import os
import tempfile

from support._backend_checks import (
    CLT_SDK, SDK_RUBY_LINK, _encode_tool_tree, file_sha256, sdk_link_parent, target_digest,
    tool_identity, tool_tree_sha256, verify_sdk_receipt,
)


def check_tool_tree_encoding():
    """SDK 核验前用独立字节预期检查编码和拒绝路径，不读取安装目录。"""
    def record(kind, path, mode, data):
        return (kind + len(path).to_bytes(8, "big") + path + mode.to_bytes(2, "big")
                + len(data).to_bytes(8, "big") + hashlib.sha256(data).digest())

    def reject(operation):
        try:
            operation()
        except (ValueError, OSError):
            return
        raise ValueError("工具树反例未拒绝")

    receipt = (f"volume: /\npath: {CLT_SDK / os.fsdecode(SDK_RUBY_LINK)}\nmode: 120755\n"
               "pkgid: com.apple.pkg.CLTools_SDK_macOS_NMOS\npkg-version: 16.4.0.0.1.1747106510")
    verify_sdk_receipt("15.5", "24F74", receipt)
    reject(lambda: verify_sdk_receipt("15.4", "24F74", receipt))
    reject(lambda: verify_sdk_receipt("15.5", "24F75", receipt))
    for old in ("macOS_NMOS", "1747106510", "Headers", "120755"):
        reject(lambda: verify_sdk_receipt("15.5", "24F74", receipt.replace(old, "other")))

    with tempfile.TemporaryDirectory(dir="/private/tmp") as temp:
        root = Path(temp) / "sdk"
        root.mkdir()
        leaf = root / os.fsdecode(SDK_RUBY_LINK)
        directory = root
        expected = b""
        for part in leaf.relative_to(root).parts[:-1]:
            directory /= part
            directory.mkdir()
            directory.chmod(0o700)
            expected += record(b"D", os.fsencode(directory.relative_to(root)), 0o700, b"")
        header = directory / "config.h"
        header.write_bytes(b"header")
        header.chmod(0o600)
        expected += record(b"F", os.fsencode(header.relative_to(root)), 0o600, b"header")

        def encode(stream):
            with sdk_link_parent(root) as held:
                return _encode_tool_tree(root, stream, ruby_parent=held)

        def verify(run, data):
            stream = io.BytesIO()
            if run(stream) != hashlib.sha256(data).hexdigest() or stream.getvalue() != data:
                raise ValueError("工具树记录或摘要与独立预期不符")

        verify(lambda out: tool_tree_sha256(root, out), expected)
        # 合成的外围安装收据不在已证闭包中。未知依赖及同名换件均不能沿用原件绑定。
        receipt_path = Path(temp) / "outside-receipt"
        receipt_path.write_bytes(b"5.8.5")
        approved = {header: (tool_identity(header.lstat()), file_sha256(header))}

        def compare_loaded(loaded):
            if not loaded or set(loaded) != approved.keys():
                raise ValueError("构建依赖范围未知或不一致")
            for path in loaded:
                if (tool_identity(path.lstat()), target_digest(path)) != approved[path]:
                    raise ValueError("构建依赖已被替换")

        compare_loaded([header])
        receipt_path.write_bytes(b"5.8.4")
        verify(lambda out: tool_tree_sha256(root, out), expected)
        compare_loaded([header])
        reject(lambda: compare_loaded(None))
        reject(lambda: compare_loaded([header, receipt_path]))
        replacement = Path(temp) / "replacement"
        replacement.write_bytes(b"header")
        replacement.chmod(0o600)
        replacement.replace(header)
        reject(lambda: compare_loaded([header]))
        reject(lambda: encode(io.BytesIO()))
        leaf.symlink_to(".")
        os.lchmod(leaf, 0o755)
        reject(lambda: tool_tree_sha256(root, io.BytesIO()))
        expected += record(b"L", SDK_RUBY_LINK, 0o755, b".")
        verify(encode, expected)
        header.write_bytes(b"other")
        if encode(io.BytesIO()) == hashlib.sha256(expected).hexdigest():
            raise ValueError("自引用所在目录的真实文件未计入摘要")
        os.lchmod(leaf, 0o754)
        reject(lambda: encode(io.BytesIO()))
        for target in ("./", "..", "ruby", "absent"):
            leaf.unlink()
            leaf.symlink_to(target)
            reject(lambda: encode(io.BytesIO()))
        leaf.unlink()
        changed_case = directory / "Ruby"
        changed_case.symlink_to(".")
        reject(lambda: encode(io.BytesIO()))
        changed_case.unlink()
        leaf.symlink_to(".")
        os.lchmod(leaf, 0o755)
        alias = directory / "alias"
        for target in (".", "ruby/config.h", "alias", "absent", "..", "../ruby/../ruby/ruby/config.h"):
            alias.symlink_to(target)
            reject(lambda: encode(io.BytesIO()))
            alias.unlink()
        outside = root / "alias"
        outside.symlink_to("../sdk/" + str(header.relative_to(root)))
        reject(lambda: encode(io.BytesIO()))
        outside.unlink()
        os.link(header, alias)
        reject(lambda: encode(io.BytesIO()))
        alias.unlink()
        os.mkfifo(alias)
        reject(lambda: encode(io.BytesIO()))
        alias.unlink()

        class Short(io.BytesIO):
            def write(self, data):
                return super().write(data[:-1])

        class Replace(io.BytesIO):
            def write(self, data):
                if data.startswith(b"L"):
                    leaf.unlink()
                    leaf.symlink_to(".")
                return super().write(data)

        reject(lambda: encode(Short()))
        reject(lambda: encode(Replace()))
        header.write_bytes(b"header")
        os.lchmod(leaf, 0o755)
        verify(encode, expected)

        def move_parent():
            with sdk_link_parent(root):
                directory.rename(directory.with_name("moved"))
                directory.mkdir()
                leaf.symlink_to(".")
                os.lchmod(leaf, 0o755)

        reject(move_parent)
