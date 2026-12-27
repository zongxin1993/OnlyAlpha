"""只运行 crates/ 的集成及文档测试和根包 OnlyAlpha 的常规功能测试。"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from support import run_rust_tests


def main() -> int:
    return run_rust_tests(__doc__, functional=True)


if __name__ == "__main__":
    raise SystemExit(main())
