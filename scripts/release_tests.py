"""显式选择发版前的升级、兼容性和 Linux 双映像检查。"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from release import main


if __name__ == "__main__":
    raise SystemExit(main())
