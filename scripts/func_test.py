"""运行 OnlyAlpha Backend 功能测试。"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from uuid import uuid4

from unit_tests import run_named_cargo_tests


ROOT = Path(__file__).resolve().parents[1]
BACKEND_AREAS = ("cli", "storage", "http", "mcp", "backtest")
REQUIRED_PREFLIGHT_CASES = {
    "configured_isolated_databases_pass_backend_preflight",
    "preflight_rejects_clickhouse_row_policy",
    "preflight_rejects_closed_cut_without_identity_key",
    "preflight_rejects_disabled_research_history_trigger",
    "preflight_rejects_disabled_factor_build_enqueue",
    "preflight_rejects_unprivileged_factor_build_enqueue",
    "preflight_rejects_deferrable_factor_build_request_key",
    "preflight_rejects_mismatched_postgres_migration_digest",
    "preflight_rejects_missing_postgres_configuration",
    "preflight_rejects_missing_research_history_frontier",
    "preflight_rejects_non_test_database_configuration",
    "preflight_rejects_overprivileged_postgres_login",
    "preflight_rejects_research_history_without_event_key",
    "preflight_rejects_underprivileged_postgres_login",
    "preflight_rejects_unprotected_research_source_history",
    "preflight_rejects_unreachable_clickhouse",
    "preflight_rejects_unreachable_postgres",
    "preflight_rejects_wrong_clickhouse_database",
    "preflight_rejects_wrong_postgres_store",
}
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
REQUIRED_STORAGE_ADMISSION_CASES = {
    "research_dataset::spot_configuration_revisions_preserve_official_minutes",
    "confirmation_commit_reply::storage_factor_confirmation_recovers_after_lost_commit_reply",
    "factor_build::storage_factor_build_certifies_exact_parameters_and_reads_ready",
    "factor_build::storage_factor_build_rejects_wrong_scope_and_uncertified_formula",
    "factor_confirmation::storage_factor_confirmation_binds_original_command_and_revision",
    "factor_confirmation::storage_factor_confirmation_rejects_superseded_input_and_revoked_agent",
    "storage_admission_denies_unprepared_original_command",
    "storage_admission_denies_held_command_without_observation_grant",
    "storage_admission_observes_absent_original_command",
    "storage_admission_observes_held_original_command",
    "storage_admission_observation_rejects_connection_failure",
    "storage_admission_concurrent_duplicate_replays_original_receipt",
    "storage_admission_rejects_identity_conflicts",
    "storage_admission_recovers_original_receipt_after_lost_commit_reply",
    "storage_admission_rejects_partial_commit_and_preserves_durability",
    "storage_admission_observes_exact_backtest_v2_preparation",
    "storage_dataset_v2_seals_and_recovers_official_input",
    "storage_dataset_v2_rejects_inexact_source_or_content",
    "storage_generation_binds_loaded_linux_artifact_and_exact_work",
    "storage_generation_rejects_mismatched_or_released_binding",
    "storage_novelty_issues_and_rechecks_original_decision",
    "storage_novelty_rejects_incomplete_or_superseded_cut",
}
REQUIRED_STORAGE_CASES = REQUIRED_STORAGE_ADMISSION_CASES | {
    "storage_takeover_recovers_original_run",
    "storage_publish_resolves_uncertain_commit",
    "storage_cold_read_verifies_original_result",
}
LINUX_ADMISSION_CASES = {
    "storage_admission_observes_absent_original_command",
    "storage_admission_observes_held_original_command",
    "storage_admission_concurrent_duplicate_replays_original_receipt",
    "storage_admission_rejects_identity_conflicts",
    "storage_admission_recovers_original_receipt_after_lost_commit_reply",
    "storage_admission_rejects_partial_commit_and_preserves_durability",
    "storage_admission_observes_exact_backtest_v2_preparation",
    "storage_generation_binds_loaded_linux_artifact_and_exact_work",
    "storage_generation_rejects_mismatched_or_released_binding",
    "storage_novelty_issues_and_rechecks_original_decision",
    "storage_novelty_rejects_incomplete_or_superseded_cut",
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


def run_storage_admission() -> int:
    if sys.platform != "darwin":
        print("storage-admission 需要 Mac 宿主与配对 Linux arm64 业务容器", file=sys.stderr)
        return 1
    host = REQUIRED_STORAGE_ADMISSION_CASES - LINUX_ADMISSION_CASES
    host_status = run_named_cargo_tests(
        test_command("storage"), host, "--test-threads=1", "--exact", *sorted(host),
    )
    container = os.environ.get("ONLYALPHA_STORAGE_LINUX_TEST_CONTAINER", "")
    if not re.fullmatch(r"[0-9a-f]{64}", container):
        print("缺少本轮冻结 Linux 验证容器完整身份", file=sys.stderr)
        return host_status or 1
    if not verify_linux_storage_runner(container):
        print("Linux 验证容器、冻结源码或执行工件无法核对", file=sys.stderr)
        return host_status or 1
    if not verify_storage_credential_boundary(container):
        print("Linux 业务进程的部署凭据隔离无法核对", file=sys.stderr)
        return host_status or 1
    context = f"/tmp/onlyalpha-source-admission-{uuid4()}.json"
    variable = f"ONLYALPHA_STORAGE_TEST_PREPARATION_CONTEXT={context}"
    try:
        linux_status = run_named_cargo_tests(
            ["docker", "exec", "--env", variable, container, "/artifacts/storage"], LINUX_ADMISSION_CASES,
            "--test-threads=1", "--exact", *sorted(LINUX_ADMISSION_CASES), argument_separator=(),
        )
        if linux_status:
            return host_status or linux_status
        # The Mac process alone starts the short-lived deployment issuer.
        case = "storage_admission_observes_exact_backtest_v2_preparation"
        paired_status = run_named_cargo_tests(
            ["env", variable, *test_command("storage")], {case}, "--test-threads=1", "--exact", case,
        )
        return host_status or paired_status
    finally:
        subprocess.run(["docker", "exec", container, "rm", "-f", "--", context], check=True)


def verify_storage_credential_boundary(container: str) -> bool:
    business_keys = {
        "BACKTEST_DAY_EVIDENCE_DIR", "BACKTEST_PREPARATION_FIXTURE", "BINANCE_SPOT_EXCHANGE_INFO_PATH",
        "CLICKHOUSE_INGEST_PASSWORD", "CLICKHOUSE_INGEST_USER", "CLICKHOUSE_PASSWORD",
        "CLICKHOUSE_POLICY_READER_PASSWORD", "CLICKHOUSE_POLICY_READER_USER", "CLICKHOUSE_ROLES",
        "CLICKHOUSE_STORAGE_POLICY", "CLICKHOUSE_TEST_DATABASE", "CLICKHOUSE_URL", "CLICKHOUSE_USER",
        "LINUX_RESEARCH_BIN_A", "LINUX_RESEARCH_BIN_B", "NATIVE_BUILD_PROOF_A", "NATIVE_BUILD_PROOF_B",
        "OPERATOR_SUBJECT_ID", "POSTGRES_BUILDER_DSN", "POSTGRES_DSN", "POSTGRES_READER_DSN",
        "POSTGRES_SEMANTIC_STORE_ID", "POSTGRES_TEST_DATABASE", "SEMANTIC_STORE_ROOT", "SOURCE_INSTALLATIONS",
        "STORAGE_TEST_RUNTIME_GENERATION", "STORAGE_TEST_RUNTIME_GENERATION_B",
        "STORAGE_TEST_PREPARATION_CONTEXT",
    }
    allowed = {f"ONLYALPHA_{name}".encode() for name in business_keys}
    probe = b"ONLYALPHA_DEPLOYMENT_ISSUER_FILE"

    def observed_keys(extra: list[str]) -> set[bytes]:
        # NUL delimiters preserve the boundary between an environment key and
        # a value that contains a newline. Only the key set leaves this function.
        output = subprocess.check_output(
            ["docker", "exec", *extra, container, "sh", "-ec",
             'test ! -e /run/onlyalpha-deployment/issuer.json && test ! -e /var/run/docker.sock && exec env -0'],
            cwd=ROOT, timeout=15,
        )
        return {field.split(b"=", 1)[0] for field in output.split(b"\0") if b"=" in field}

    def allowed_environment(keys: set[bytes]) -> bool:
        reserved = (b"POSTGRES_", b"PGPASSWORD", b"PGPASSFILE", b"PGSERVICE")
        return all(
            key in allowed if key.startswith(b"ONLYALPHA_") else not key.startswith(reserved)
            for key in keys
        )

    try:
        directory = os.environ["ONLYALPHA_STORAGE_TEST_ISSUER_DIRECTORY"]
        issuer = Path(directory).resolve(strict=True)
        if not issuer.is_dir():
            return False
        mounts = json.loads(subprocess.check_output(
            ["docker", "inspect", "--type", "container", "--format", "{{json .Mounts}}", container],
            cwd=ROOT, timeout=15,
        ))
        for mount in mounts:
            source = Path(mount["Source"]).resolve()
            if source.is_relative_to(issuer) or issuer.is_relative_to(source):
                return False
        ordinary = observed_keys([])
        if not allowed_environment(ordinary):
            return False
        injected = observed_keys(["--env", probe.decode() + "=/run/onlyalpha-deployment/issuer.json"])
        if injected != ordinary | {probe} or allowed_environment(injected):
            return False
    except (OSError, subprocess.SubprocessError, KeyError, ValueError):
        return False
    print("Linux 普通进程无部署凭据文件或控制套接字，误注入的凭据定位符被门禁拒绝")
    return True


def verification_source_sha256(root: Path) -> str:
    """Bind Linux evidence to the same source and file modes as Guard."""
    ignored = {".git", ".quality", "__pycache__", ".venv", "node_modules", "target", ".pytest_cache"}
    files = {}
    total = 0
    for directory, dirs, names in os.walk(root, followlinks=False):
        parent = Path(directory)
        if any((parent / name).is_symlink() for name in [*dirs, *names]):
            raise ValueError("冻结验证源码包含符号链接")
        dirs[:] = sorted(set(dirs) - ignored)
        for name in names:
            path = parent / name
            relative = path.relative_to(root).as_posix()
            if (
                relative.startswith("docs/superpowers/evidence/")
                or name.startswith(".env")
                or name.endswith((".log", ".pyc"))
            ):
                continue
            if not path.is_file():
                raise ValueError("冻结验证源码包含非普通文件")
            with path.open("rb") as stream:
                if name.startswith("._") and stream.read(4) == b"\x00\x05\x16\x07":
                    continue
                stream.seek(0)
                stat = os.fstat(stream.fileno())
                total += stat.st_size
                if total > 100_000_000 or len(files) >= 10_000:
                    raise ValueError("冻结验证源码超限")
                digest = hashlib.sha256(stream.read()).hexdigest()
            files[relative] = f"{stat.st_mode & 0o777:03o}:{digest}"
    if not files:
        raise ValueError("找不到冻结验证源码")
    encoded = json.dumps(files, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest()


def verify_linux_storage_runner(container: str) -> bool:
    image = "docker.io/library/rust@sha256:0a555e8b51945db91fd7b8411b4272bb5b8bfa04261d31eaeb2ada564bc02632"
    required_artifacts = ("OnlyAlpha-A", "OnlyAlpha-B", "storage")
    try:
        # Limit inspection to public configuration. The runner's environment
        # contains the isolated database credentials.
        description = subprocess.check_output(
            [
                "docker", "inspect", "--type", "container", "--format",
                '{{json .Config.Image}}\n{{json (index .Config.Labels "onlyalpha.source-snapshot")}}'
                "\n{{json .State.Running}}\n{{json .Mounts}}\n{{json .HostConfig.NetworkMode}}",
                container,
            ],
            cwd=ROOT, text=True, timeout=15,
        )
        configured_image, frozen_digest, running, mounts, network = map(json.loads, description.splitlines())
        if not running or configured_image != image or network != "onlyalpha-dev-database":
            return False
        roots = {mount["Destination"]: mount for mount in mounts}
        if any(roots[path]["RW"] for path in ("/source", "/artifacts")) or "/var/run/docker.sock" in roots:
            return False
        if (
            frozen_digest != verification_source_sha256(ROOT)
            or frozen_digest != verification_source_sha256(Path(roots["/source"]["Source"]))
        ):
            return False
        receipt = json.loads(subprocess.check_output(
            ["docker", "exec", container, "cat", "/artifacts/build-evidence.json"], cwd=ROOT, timeout=15,
        ))
        frozen = Path(roots["/source"]["Source"])
        artifacts = Path(roots["/artifacts"]["Source"])
        lock_digest = hashlib.sha256((frozen / "Cargo.lock").read_bytes()).hexdigest()
        if (receipt["source_sha256"] != frozen_digest or receipt["builder_image"] != image
                or receipt["cargo_lock_sha256"] != lock_digest):
            return False
        for artifact in required_artifacts:
            actual = subprocess.check_output(
                ["docker", "exec", container, "sha256sum", f"/artifacts/{artifact}"],
                cwd=ROOT, text=True, timeout=15,
            ).split()[0]
            if receipt["artifacts"][artifact] != actual:
                return False
        if receipt["artifacts"]["OnlyAlpha-A"] == receipt["artifacts"]["OnlyAlpha-B"]:
            return False
        if not verify_native_build_evidence(container, artifacts, image, frozen_digest, lock_digest, receipt):
            return False
    except (OSError, subprocess.SubprocessError, KeyError, ValueError, IndexError):
        return False
    return True


def verify_native_build_evidence(
    container: str, artifacts: Path, image: str, source_digest: str, lock_digest: str, receipt: dict,
) -> bool:
    def evidence(name: str) -> bytes:
        path = artifacts / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size > 8 * 1024 * 1024:
            raise ValueError("Linux 构建证据的路径或大小无效")
        return path.read_bytes()

    snapshot = json.loads(evidence("source-snapshot.json"))
    snapshot_bytes = json.dumps(
        snapshot["files"], ensure_ascii=False, sort_keys=True, separators=(",", ":"),
    ).encode()
    if (snapshot["id"] != source_digest
            or hashlib.sha256(snapshot_bytes).hexdigest() != source_digest
            or hashlib.sha256(evidence("cargo-lock.txt")).hexdigest() != lock_digest):
        return False
    graph = evidence("cargo-closure.txt")
    compiler = evidence("rustc-version.txt")
    if not graph or not compiler:
        return False
    target = "aarch64-unknown-linux-musl"
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, timeout=15).strip()
    for label, post_link in (("A", "none"), ("B", "strip--strip-all")):
        name = f"OnlyAlpha-{label}"
        handoff = json.loads(evidence(f"handoff-{label}.json"))
        closure = evidence(f"handoff-{label}.closure")
        descriptor = json.loads(subprocess.check_output(
            ["docker", "exec", container, f"/artifacts/{name}", "--describe-native-runtime"],
            cwd=ROOT, timeout=60,
        ))
        source = handoff["source"]
        artifact = handoff["image"]
        fields = [line.split("=", 1) for line in closure.decode().splitlines()]
        if len(fields) != 11 or dict(fields) != {
            "image": image, "repository": "OnlyAlpha", "source_snapshot": source_digest,
            "source_revision": revision, "cargo_lock": lock_digest,
            "cargo_target_graph": hashlib.sha256(graph).hexdigest(),
            "rustc_metadata": hashlib.sha256(compiler).hexdigest(), "target": target,
            "toolchain": source["toolchain"], "post_link": post_link,
            "cargo_arguments": f"rustc --locked --offline --target {target} --release -p onlyalpha --bin OnlyAlpha -- -C strip=none",
        }:
            return False
        if (handoff["schema_version"] != 2 or handoff["contract"] != "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V2"
                or handoff != descriptor["build_handoff"]
                or source["repository"] != "OnlyAlpha" or source["revision"] != revision
                or source["source_sha256"] != source_digest or source["cargo_lock_sha256"] != lock_digest
                or source["closure_sha256"] != hashlib.sha256(closure).hexdigest()
                or artifact["artifact_sha256"] != receipt["artifacts"][name]
                or artifact["artifact_size"] != (artifacts / name).stat().st_size or artifact["target"] != target):
            return False
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument(
        "--area",
        choices=(*BACKEND_AREAS, "storage-admission", "backtest-input"),
        help="运行指定功能的测试",
    )
    selection.add_argument("--preflight", action="store_true", help="只核验隔离测试环境")
    args = parser.parse_args()

    try:
        if args.area == "backtest-input":
            return run_backtest_input()
        if args.area == "cli":
            return run_named_cargo_tests(test_command("cli"), REQUIRED_CLI_CASES)
        # The probes only read existing services, and each unreachable case
        # owns its own ephemeral listener. The storage writers remain serial.
        status = run_named_cargo_tests(
            test_command("preflight"), REQUIRED_PREFLIGHT_CASES, "--test-threads=4",
        )
        if status != 0 or args.preflight:
            return status
        if args.area == "storage-admission":
            return run_storage_admission()
        if args.area not in (None, "storage"):
            return run_tests(args.area)
        status = run_named_cargo_tests(
            test_command("storage"), REQUIRED_STORAGE_CASES, "--test-threads=1",
        )
        if status != 0 or args.area == "storage":
            return status
        return run_tests(*(area for area in BACKEND_AREAS if area != "storage"))
    except OSError as error:
        print(f"无法运行 Cargo：{error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
