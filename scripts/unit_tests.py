"""只运行 crates/ 各库和根包 OnlyAlpha 的单元测试。"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support import run_rust_tests


def main() -> int:
    return run_rust_tests(__doc__, functional=False)


if __name__ == "__main__":
    raise SystemExit(main())
