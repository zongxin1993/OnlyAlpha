"""功能测试共用的协议用例发现。"""

import re
import sys


def run_protocol(directory, protocol):
    import unittest

    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    for path in sorted(directory.glob("test_*")):
        if path.suffix not in (".py", ".rs"):
            continue
        if not re.fullmatch(r"test_[a-z][a-z0-9]*(_[a-z0-9]+)+", path.stem):
            print(f"用例文件名不符合项目和子功能约定 {path.name}", file=sys.stderr)
            return 1
        if path.suffix == ".rs":
            print(f"协议用例缺少获准的 Cargo 目标 {path.name}", file=sys.stderr)
            return 1
        cases = loader.loadTestsFromName(f"{directory.name}.{path.stem}")
        if not cases.countTestCases():
            print(f"未发现协议用例 {path.name}", file=sys.stderr)
            return 1
        suite.addTests(cases)
    if not suite.countTestCases():
        print(f"{protocol} 未就绪，执行 0 项", file=sys.stderr)
        return 3
    result = unittest.TextTestRunner().run(suite)
    return int(not result.wasSuccessful() or bool(result.skipped))
