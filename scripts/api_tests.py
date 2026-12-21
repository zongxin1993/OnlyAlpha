"""仅验证对外 HTTP/OpenAPI 接口。"""

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from api import run


def main() -> int:
    argparse.ArgumentParser(description=__doc__, allow_abbrev=False).parse_args()
    return run()


if __name__ == "__main__":
    raise SystemExit(main())
