"""运行 OnlyAlpha Backend 功能测试。"""

import argparse
import subprocess
import sys
from pathlib import Path

from unit_tests import run_named_cargo_tests


ROOT = Path(__file__).resolve().parents[1]
BACKEND_AREAS = ("cli", "storage", "http", "mcp", "backtest")
REQUIRED_CLI_CASES = {
    "backtest_help_lists_the_three_supported_invocations",
    "backtest_receipt_lookup_reports_unavailable_with_the_submission_id",
    "backtest_rejects_pairwise_conflicts_between_invocations",
    "backtest_requires_a_complete_invocation",
    "backtest_run_query_reports_unavailable_with_the_run_id",
    "backtest_submission_reports_unavailable_with_the_submission_id",
    "help_identifies_the_program_and_version_option",
    "unknown_option_fails_with_a_help_hint",
    "version_reports_the_workspace_release",
}
REQUIRED_BINANCE_CASES = {
    "controlled_millisecond_funding_pair_revalidates_the_independent_original_row",
    "input_official_minute_day_replay",
    "input_funding_original_0800",
    "input_funding_original_1600",
    "official_funding_history_preserves_exact_times_and_neighboring_settlements",
    "retained_archive_bytes_cover_the_four_official_minute_series",
    "retained_archive_rejects_wrong_digest_missing_minutes_and_duplicate_slots",
    "retained_funding_observation_derives_a_simulation_pair_from_the_same_row",
    "retained_millisecond_observation_cannot_be_rounded_into_a_simulation_pair",
}


def test_command(*targets: str) -> list[str]:
    command = ["cargo", "test", "--locked", "-p", "onlyalpha"]
    for target in targets:
        command.extend(("--test", target))
    return command


def run_backtest_input() -> int:
    runtime = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "unit_tests.py"), "--backtest-input"],
        cwd=ROOT, check=False,
    ).returncode
    evidence = run_named_cargo_tests(
        ["cargo", "test", "--locked", "-p", "onlyalpha-data-source-binance", "--test", "backtest-input-evidence"],
        REQUIRED_BINANCE_CASES,
    )
    return runtime or evidence


def run_tests(*targets: str) -> int:
    return subprocess.run(test_command(*targets), cwd=ROOT, check=False).returncode


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--area", choices=(*BACKEND_AREAS, "backtest-input"), help="运行指定功能的测试")
    selection.add_argument("--preflight", action="store_true", help="只核验隔离测试环境")
    args = parser.parse_args()

    try:
        if args.area == "backtest-input":
            return run_backtest_input()
        if args.area == "cli":
            return run_named_cargo_tests(test_command("cli"), REQUIRED_CLI_CASES)
        status = run_tests("preflight")
        if status != 0 or args.preflight:
            return status
        return run_tests(args.area) if args.area else run_tests(*BACKEND_AREAS)
    except OSError as error:
        print(f"无法运行 Cargo：{error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
