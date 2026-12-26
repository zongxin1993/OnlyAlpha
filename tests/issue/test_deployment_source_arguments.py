from __future__ import annotations

from io import BytesIO
from types import SimpleNamespace
from .offline import reject
from uuid import uuid4
import json

from support._backend_checks import (
    DeploymentCases, INVALID_INSTALLATIONS, deployment_choice, fixture_integer, source_arguments,
)


def check_deployment_source_arguments():
    # 子进程先退出时仍须回收签发操作，且不能让清理覆盖主用例的错误位置。
    for pending in (False, True):
        cleaned = []
        child = SimpleNamespace(stdin=BytesIO(), stderr=BytesIO())
        deployment = SimpleNamespace(
            pending=SimpleNamespace(communicate=lambda **_: cleaned.append(True)) if pending else None,
            admin=SimpleNamespace(connection=None, disabled=False, close=lambda: None),
            relay=None, scratch=None, identities=(), role_identities=lambda: (),
        )
        if (list(DeploymentCases.observations(deployment, child)) or not child.stdin.closed
                or deployment.settled != (not pending) or cleaned != ([True] if pending else [])):
            raise ValueError("签发收尾状态与实际回收不一致")

    actor = "onlyalpha-storage-operator"
    peer = "onlyalpha-storage-observer-" + str(uuid4())
    grant = ["grant-backtest-source", str(uuid4()), actor, str(uuid4()), "a" * 64,
             "binance.spot.market_data.live", "GLOBAL", "BTCUSDT.BINANCE"]
    local = [str(uuid4()), "b" * 64, "onlyalpha.local", "FROZEN", "BTCUSDT.BINANCE"]
    context = {"peer_subject": peer, "local": dict(zip(
        ("integration_id", "integration_revision_fingerprint", "source_id", "environment", "instrument_id"), local))}
    release = ["issue-backtest-release", "c" * 64]
    for args in (grant, ["revoke-backtest-source", grant[1], peer, *local], release):
        source_arguments(context, release[1], "issuer", args)
    for profile in ("BTC_SPOT_MINUTE_BACKTEST_V1", "BTC_USDM_MINUTE_BACKTEST_V1"):
        source_arguments(context, release[1], "issuer", release + [profile])
        reject("签发", source_arguments, context, release[1], "issuer", release + [profile, profile])
        reject("签发", source_arguments, context, release[1], "issuer", release + [profile + "_other"])
    contract = [str(uuid4()), "f" * 64]
    context["recorded_usdm"] = dict(integration_id=contract[0], integration_revision_fingerprint=contract[1])
    for role in ("contract", "mark", "index", "funding"):
        args = [*grant[:3], *contract, f"binance.usdm.{role}.archive", "GLOBAL", "BTCUSDT-PERP.BINANCE"]
        source_arguments(context, release[1], "issuer", args)
        reject("签发", source_arguments, context, release[1], "issuer", args[:4] + ["e" * 64] + args[5:])
        reject("签发", source_arguments, context, release[1], "issuer", args[:-1] + ["BTCUSDT.BINANCE"])
    reject("签发", source_arguments, context, release[1], "issuer", args[:5] + ["binance.usdm.other.archive"] + args[6:])
    for index, value in enumerate(("psql", "not-a-command", "admin", "../", "z" * 64, "other", "SPOT", "*")):
        altered = list(grant)
        altered[index] = value
        reject("签发", source_arguments, context, release[1], "issuer", altered)
    reject("签发", source_arguments, context, release[1], "issuer", grant + ["other"])
    reject("签发", source_arguments, context, "d" * 64, "issuer", release)
    reject("签发", source_arguments, context, release[1], "withhold", grant)
    for invalid in (False, 0, -1, "1", 2147483648, "1; SELECT 1"):
        reject("会话", fixture_integer, invalid)
    template = json.dumps({"artifact_sha256": "a", "configuration": {"captured_at_ns": 100},
                           "execution_market": {"artifact_sha256": "b", "budget": {"max_tables": 1}},
                           "simulation": {"fee_rate": "0.001"}})
    decisions = {json.dumps(deployment_choice(template, "unique", variant), sort_keys=True)
                 for variant in ("issuer", *INVALID_INSTALLATIONS)}
    if len(decisions) != 9:
        raise ValueError("签发反例重复或变异未生效")
    reject("未登记", deployment_choice, template, "unique", "other")
