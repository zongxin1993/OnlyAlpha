"""仅验证对外 HTTP/OpenAPI 接口。"""

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from api import prepare_minute_handoff, run, run_minute_mean
from support import _backend_checks as backend


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    group = parser.add_mutually_exclusive_group()
    for action in ("build-minute-mean", "handoff-minute-mean", "minute-mean"):
        group.add_argument("--" + action, nargs=2, metavar=("STORE_UUID", "CANDIDATE"))
    parser.add_argument("--previous-minute-activation", metavar="COMMAND_UUID",
                        help="同一开发空间已激活时，查证指定激活命令的正式回执")
    args = parser.parse_args()
    if args.previous_minute_activation is not None and not args.minute_mean:
        parser.error("前序激活命令只适用于 --minute-mean")
    if args.build_minute_mean:
        store, target = args.build_minute_mean
        backend.prepare_native_candidates(Path(target), development_store=store)
        return 0
    if args.handoff_minute_mean:
        store, target = args.handoff_minute_mean
        prepare_minute_handoff(store, Path(target))
        return 0
    if args.minute_mean:
        store, target = args.minute_mean
        return run_minute_mean(store, Path(target), args.previous_minute_activation)
    return run()


if __name__ == "__main__":
    raise SystemExit(main())
