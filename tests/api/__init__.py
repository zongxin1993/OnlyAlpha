"""HTTP/OpenAPI 实际监听、导出和产品客户端。"""

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from support import _backend_checks as backend


def check_inventory() -> None:
    cases = {p.name for p in Path(__file__).parent.glob("test_*") if p.suffix in (".rs", ".py")}
    if cases != {"test_http_transport.rs", "test_http_publication.rs"}:
        raise ValueError(f"HTTP 测试缺失或未登记 {sorted(cases)}")


def minute_paths(namespace, destination):
    if not re.fullmatch(backend.UUID4_TEXT, namespace):
        raise ValueError("开发配对需要本批 UUID4")
    if not destination.is_absolute() or destination.resolve(strict=True) != destination:
        raise ValueError("必须明确指定无凭据构建原件目录")
    root = backend.require_isolated_role("storage").parent / ("minute-" + namespace)
    backend.private_directory(root)
    backend.private_directory(root / "files")
    artifacts = destination / "artifacts"
    backend.private_directory(artifacts)
    return root, artifacts


def minute_witness(build, namespace, artifacts):
    """无登录读回本批来源、编译器、闭包、实际 ELF、探针和功能测试程序。"""
    receipt = json.loads(backend.role_record(artifacts / "build-evidence.json"))
    source = backend.verification_source_sha256(build.source)
    image = backend.linux_builder().image
    lock = backend.file_sha256(build.source / "Cargo.lock")
    actual = {name: backend.target_digest(artifacts / name) for name in ("OnlyAlpha-A", "storage", "spot-probe.wasm")}
    if receipt != dict(source_sha256=source, builder_image=image, cargo_lock_sha256=lock, artifacts=actual):
        raise ValueError("单映像构建清单或实际原件不符")
    originals = {}
    if not backend.verify_native_build_evidence(build, artifacts, image, source, lock, receipt,
                                                development_store=namespace, originals=originals):
        raise ValueError("单映像的源码、工件或开发空间不符")
    if set(originals) != {"handoff-A.json", "handoff-A.closure"}:
        raise ValueError("开发交接只允许一份映像")
    return originals, actual


def prepare_minute_handoff(namespace, destination):
    """由本机隔离配对准备方显式执行。运行用例不签发自身工件。"""
    with backend.linux_build() as build:
        root, artifacts = minute_paths(namespace, destination)
        program = backend.minute_test_program(build)
        originals, actual = minute_witness(build, namespace, artifacts)
        backend.target_digest(program.files[program.executable], actual["storage"])
        program.verify()
        build.verify()
        with backend.preparation_lock() as verify:
            backend.verify_linux_endpoints(build.preflight_launcher(), verify)
            approved = root / ("approved-" + actual["OnlyAlpha-A"])
            approved.mkdir(mode=0o700)
            for name, data in originals.items():
                if backend.role_record(artifacts / name, 8 * backend.MIB) != data:
                    raise ValueError("交接前原件改变")
                with os.fdopen(os.open(approved / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o400), "wb") as stream:
                    stream.write(data)
                    stream.flush()
                    os.fsync(stream.fileno())
            print("开发单映像已交付", namespace, actual["OnlyAlpha-A"], flush=True)


def minute_inputs(namespace, destination, sources):
    """安装只读的币安现货与永续日档，应用与独立签发方不持有管理登录。"""
    data = backend.ROOT / "test-data/crypto-backtest"
    manifests = (
        "9573ac6768bd7b737a3023bb5d424348544a7431b72a5c6bc13f55519df2f7ce",
        "fe27ddbee744d3505197fbef909ca52d089623b73a5c204673ac039a89bf3b4d",
        "b6a9854b1b976f48cf48096c41f3aa69af583fd4eaaca8621aab318ebc1bf904",
        "3e0e48e96f428a9897f1ceb91f1d454a016633302f0f10f9e3d7f283f08c885c",
        "b352d2db8affeb86ed66a5918b2d293fe1e56e79bf65b19fdf52943371e1b29d",
    )

    def retain(directory, raw, pin, name=None):
        if hashlib.sha256(raw).hexdigest() != pin:
            raise ValueError("冻结组件、币安归档或原件摘要不符")
        target = directory / (name or pin)
        if target.exists():
            if target.read_bytes() != raw:
                raise ValueError("同一路径的原件不一致")
        else:
            target.write_bytes(raw)
            target.chmod(0o400)
        return pin

    def install(root, type_id, references=False):
        plugin = root / type_id
        plugin.mkdir(mode=0o700)
        inputs = plugin / "input"
        inputs.mkdir(mode=0o700)
        pins = {"execution": "068960f02a721caa4363db37834de4d913a3737f8109049bbbd314cc6a726b42",
                "verifier": "5d895afc3d85056644f396f3bbf94a64a3edac8fe0c643ee98018721baa4f4d6"}
        if references:
            pins.update(reference_execution="541fe68f140006c9a9a3191e2bdbc1a792459974f64d49d906cec2947a6c4059",
                        reference_verifier="1665bb603c5807dcf49ca368a1d86e3fa3378b8077172476775337970deb6207")
        for role, pin in pins.items():
            name = ("component" if role == "execution" else role) + ".wasm"
            home = "verified-references" if role.startswith("reference_") else "verified-source"
            retain(plugin, backend.role_record(destination.parent / home / name, 16 * backend.MIB), pin, name)
        descriptor = dict(plugin_id="onlyalpha-data-source-binance", version=backend_version(),
                          world="onlyalpha:provider/frozen-source-v1@1.0.0",
                          verifier_world="onlyalpha:provider/frozen-source-verifier-v1@1.0.0", artifacts=pins)
        return inputs, dict(schema_version=2, semantic_store_id=namespace, type_id=type_id,
                            configuration_operator="onlyalpha-storage-operator", descriptor=descriptor)

    def archive_objects(inputs, folder, pins, extra):
        return dict(archive=retain(inputs, (folder / "official-zip.body").read_bytes(), pins["zip_sha256"]),
                    checksum=retain(inputs, (folder / "official-checksum.body").read_bytes(), pins["checksum_sha256"]),
                    **extra)

    def perpetual(root, day, common, archives, evidence):
        inputs, usdm = install(root, "binance.usdm.contract.archive", references=True)
        model = retain(inputs, (data / "usdm-instrument-v1.json").read_bytes(),
                       "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e")
        configs = {}
        for role in ("contract", "mark", "index"):
            pins = archives[role]
            configs[role] = dict(common, zip_uri=pins["zip_uri"], member_sha256=pins["csv_sha256"],
                                 objects=archive_objects(inputs, day / role, pins, dict(instrument=model)))
        usdm["configurations"] = [dict(configs["contract"], schema_version=3)]
        funding = dict(instrument=model)
        receipts = {}
        for name, pin in evidence["receipts_sha256"].items():
            receipt = (day / "funding" / (name + ".json")).read_bytes()
            if hashlib.sha256(receipt).hexdigest() != pin:
                raise ValueError("币安资金费回执与核准原件不符")
            headers = (day / "funding" / (name + ".headers")).read_bytes()
            proof = json.loads(receipt)
            if hashlib.sha256(headers).hexdigest() != proof["headers_sha256"]:
                raise ValueError("币安资金费响应头摘要不符")
            receipts[name] = dict(receipt=receipt.decode(), headers=headers.decode())
            funding[name] = retain(inputs, (day / "funding" / (name + ".body")).read_bytes(), proof["body_sha256"])
        raw = backend.compact_json(receipts)
        funding["receipts"] = retain(inputs, raw, hashlib.sha256(raw).hexdigest())
        configs["funding"] = dict(common, objects=funding, rule_version="ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1",
                                  exact_ms=evidence["exact_ms"])
        usdm["descriptor"]["references"] = dict(
            world="onlyalpha:provider/frozen-reference-v1@1.0.0",
            verifier_world="onlyalpha:provider/frozen-reference-verifier-v1@1.0.0",
            configurations={role.upper(): dict(configs[role], kind=role.upper(), schema_version=4,
                                                data_version="official-minute-usdm-2026-12-01-v1")
                            for role in ("mark", "index", "funding")})
        return inputs, usdm

    # 前两日的清单只含行情归档，从第三日起清单也固定资金费时刻和六份回执。
    first = dict(exact_ms=[1796083200000, 1796112000000, 1796140800007], receipts_sha256={
        "www-funding-rate": "b228c8166c438713b740768ebb4e0dafd92e6deb3eab978c25710429363aea4d",
        "funding-paged-1": "19b78529865a9578917a49f2ab0b893edbefb593bf8054a9b0447ae2ad07ef5c",
        "funding-paged-2": "24a9a712939d8d13d077e78438732f05b0c30920b743ef76f87db843e45f2163",
        "funding-paged-3": "ef678a13ce3f37220c614525d2f343088d82b20db7c4ecf9c6a326e8cf08ae6c",
        "funding-after-right": "65b97b7ea43e194de8d96c7ca770b815cdcd432ae30599bf203fbe0cb3e4f60a",
        "funding-exact-slot": "305aa9c6048c9b464c15abd3476d195b8cd4e90cf6859db81cef759038c0122d"
    })
    second = dict(exact_ms=[1796169600000, 1796198400000, 1796227200000], receipts_sha256={
        "funding-after-right": "39d67698e5c2b9a4a8df14d71332be7deb0fb09a88a60f7d454781664562a099",
        "funding-exact-slot": "92b66bb7fc3b00bbdc5f2b81915ab33dce3749f5ac638be6ed89255086987f3f",
        "funding-paged-1": "d34796842a5fda8c62c000759a959fb26a60652345a80d62331989d5c0cca0b2",
        "funding-paged-2": "4b44ae2e4f1280d8c6694b6cb7d99a732c89dacae41f00f7dc706589fa38d5ff",
        "funding-paged-3": "3cd67c971362150ce502047373ad338c0b60c0ca8df402e351f6d5f20315ba16",
        "www-funding-rate": "3850c2273ae0da34fe716a1feef7b83fc78ce2d4bf5e0da5d77410f969f384a7"
    })

    def installation_pin(usdm):
        """旧日只读授权独立核算，不从运行中返回的声明或数据库反推。"""
        version = "BINANCE_USDM_BTCUSDT_KLINE_1M_CSV@1"
        source = hashlib.sha256(b"BINANCE_USDM_BTCUSDT_KLINE_1M_PUBLIC_ARCHIVE").hexdigest()
        grid = hashlib.sha256(backend.compact_json(["UTC_24X7_UNINTERRUPTED_MINUTE_GRID", 1])).hexdigest()
        scope = dict(source_id=source, data_version=version, market="USDM", source_definition="BINANCE_USDM_1M_LAST_RAW",
                     primary_object_role="archive", calendar_fingerprint=grid)
        descriptor = usdm["descriptor"]
        profile = dict(plugin_id=descriptor["plugin_id"], version=descriptor["version"], provider="binance",
                       venue="BINANCE", market="USDM", environment="GLOBAL", source_id=usdm["type_id"],
                       normalizer="binance.usdm.contract.minute.archive", historical_trade_minutes=[1], frozen_scope=scope)
        original = dict(configuration=usdm["configurations"][0], descriptor=descriptor, profile=profile)
        return hashlib.sha256(backend.compact_json(original)).hexdigest()

    previous = sources.parent / "previous"
    previous.mkdir(mode=0o700)
    recorded = []
    inputs, spot = install(sources, "binance.spot.market_data")
    snapshot = data / "binance-2026-12-01/spot/exchangeInfo.json"
    info = retain(inputs, snapshot.read_bytes(), backend.SPOT_SNAPSHOT_SHA256, "exchange_info")
    spot["configurations"] = []
    for index, pin in enumerate(manifests):
        date = f"2026-12-{index + 1:02d}"
        day = data / f"binance-{date}"
        path = day / "archives.json" if index else data / f"usdm-official-day-sources-{date}.json"
        raw = path.read_bytes()
        if hashlib.sha256(raw).hexdigest() != pin:
            raise ValueError(f"{date} 归档清单指纹不符")
        manifest = json.loads(raw)
        if manifest["utc_day"] != date:
            raise ValueError(f"{date} 归档清单日期不符")
        # 日界固定在 UTC 零点。资金费首笔可能晚几毫秒，原始时间只用于封存参考序列。
        common = dict(environment="GLOBAL", timeout_ns=1_000_000_000, day_start_ms=1796083200000 + index * 86_400_000)
        pins = manifest["archives"]["spot"]
        objects = archive_objects(inputs, day / "spot", pins, dict(exchange_info=info))
        spot["configurations"].append(dict(common, schema_version=1, member_sha256=pins["csv_sha256"], objects=objects))

        root = sources if index + 1 == len(manifests) else previous / str(index + 1)
        if root != sources:
            root.mkdir(mode=0o700)
        evidence = (first, second)[index] if index < 2 else manifest["funding"]
        contract, usdm = perpetual(root, day, common, manifest["archives"], evidence)
        if recorded:
            usdm["recorded_usdm_installations"] = recorded.copy()
        backend.fixture_record(contract.parent / "installation.json", usdm)
        if root != sources:
            backend.check_source_directory(root)
            recorded.append(installation_pin(usdm))
    backend.fixture_record(inputs.parent / "installation.json", spot)
    backend.check_source_directory(sources)


def backend_version():
    import tomllib
    return tomllib.loads((backend.ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def minute_issue(request, generation, root, mounts, launch, verify):
    """仅接收两种固定操作。外层启动签发进程，业务测试拿不到签发登录。"""
    if not isinstance(request, list) or len(request) != 3 or request[:2] != ["ready", "issuer"]:
        raise ValueError("未识别的分钟签发请求")
    args = request[2]
    if not isinstance(args, list) or not all(isinstance(s, str) for s in args):
        raise ValueError("签发参数无效")
    profiles = {"BTC_SPOT_MINUTE_BACKTEST_V1", "BTC_USDM_MINUTE_BACKTEST_V1"}
    pairs = {("binance.spot.market_data.live", "GLOBAL", "BTCUSDT.BINANCE")}
    pairs.update((f"binance.usdm.{role}.archive", "GLOBAL", "BTCUSDT-PERP.BINANCE")
                 for role in ("contract", "mark", "index", "funding"))
    if not (len(args) == 3 and args[:2] == ["issue-backtest-release", generation] and args[2] in profiles) and not (
            len(args) == 8 and args[0] == "grant-backtest-source" and args[2] == "onlyalpha-storage-operator"
            and re.fullmatch(backend.UUID4_TEXT, args[1]) and re.fullmatch(backend.UUID4_TEXT, args[3])
            and re.fullmatch("[a-f0-9]{64}", args[4]) and tuple(args[5:]) in pairs):
        raise ValueError("签发范围超出本次双市场分钟开发验收")
    verify()
    with tempfile.TemporaryDirectory() as tmp:
        delivery = backend.deployment_mounts(Path(tmp).resolve(strict=True), root / "issuer.json")
        command = [*backend.linux_container(loopback=True), "-i", *mounts, *delivery,
                   *backend.linux_mount(root / "files/semantic", "/owners", writable=True),
                   *launch, "deployment", *args]
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              env=backend.clean_environment(), bufsize=0) as deploy:
            try:
                if backend.fixture_line(deploy.stdout) != b"READY":
                    raise ValueError("签发进程未就绪")
                yield "READY"
                stdout, stderr = deploy.communicate(b"START\n", timeout=60)
                yield "STARTED"
                if deploy.returncode or stderr or not 0 < len(stdout) <= 131072:
                    code = stderr.strip() if re.fullmatch(rb"[A-Z_]+\n?", stderr) else b"NO_RECEIPT"
                    raise ValueError(f"正式签发未通过 {code.decode()}")
                verify()
                yield {"code": 0, "receipt": json.loads(stdout)}
            finally:
                if deploy.poll() is None:
                    deploy.communicate(timeout=30)


def minute_exchange(process, config, generation, root, common, launch, verify):
    pending = None
    marker = b"ONLYALPHA_ISSUANCE "
    receipts = set()
    count = 0
    try:
        process.stdin.write(backend.case_payload(config) + b"\n")
        while line := process.stderr.readline(16385):
            if not line.endswith(b"\n") or len(line) > 16384:
                raise ValueError("分钟验收响应不完整")
            if line.startswith(b"ONLYALPHA_TEST "):
                print(line.decode().strip(), flush=True)
                if line.startswith(b"ONLYALPHA_TEST minute_mean "):
                    receipts.add(line.split()[2])
                continue
            if not line.startswith(marker):
                raise ValueError("分钟验收出现未登记输出")
            message = json.loads(line[len(marker):])
            if pending is None:
                pending = minute_issue(message, generation, root, common, launch, verify)
                action = "start"
            elif message != [action]:
                raise ValueError("签发启动或完成次序不符")
            else:
                action = "finish"
            reply = next(pending)
            if isinstance(reply, dict):
                count += 1
                pending.close()
                pending = None
            process.stdin.write(backend.compact_json(reply) + b"\n")
    finally:
        process.stdin.close()
        if pending is not None:
            pending.close()
    output = process.stdout.read().decode()
    code = process.wait(timeout=30)
    if code:
        # 只显示本例 panic 行号、领域错误和断言位置，避免输出配置内容。
        for line in output.splitlines():
            if ("panicked at " in line or re.fullmatch(r"[a-z-]+ [A-Z_]+", line)
                    or re.fullmatch(r"(?:.*(?:Err|错误|失败).*[:：] )?[A-Za-z_]{1,60}", line)
                    or re.fullmatch(r"(?:backtests|factors)[/a-z_-]* (?:String\()?\"?[A-Z_]+\"?\)?", line)
                    or re.fullmatch(r"(?:\s*(?:left|right): )?\"?[A-Z_0-9.]+\"?", line)):
                print(line, file=sys.stderr)
            for error in re.findall(r'"code":\s*"([A-Z_]+)"', line):
                print(error, file=sys.stderr)
        raise ValueError("分钟实库用例失败")
    # 每日现货一份、永续四份来源授权，另有两市场各一份发布签发。
    if receipts != {b"spot", b"spot_range", b"spot_five", b"usdm", b"usdm_five"} or count != 27:
        raise ValueError("缺少双市场验收回执或签发操作")
    return output


def run_minute_mean(namespace, destination, previous=None):
    check_inventory()
    backend.check_local_inputs(required=True)
    with backend.linux_build(dependencies=False) as build:
        root, artifacts = minute_paths(namespace, destination)
        originals, actual = minute_witness(build, namespace, artifacts)
        approved = root / ("approved-" + actual["OnlyAlpha-A"])
        backend.private_directory(approved)
        if {p.name for p in approved.iterdir()} != set(originals):
            raise ValueError("隔离部署交接清单不一致")
        for name, raw in originals.items():
            if backend.role_record(approved / name, 8 * backend.MIB) != raw:
                raise ValueError("缺少本批单映像的独立交接")
        generation = backend.describe_native(build, artifacts, "A")["runtime_generation_fingerprint"]
        launcher = build.preflight_launcher()
        storage = backend.linux_mount(artifacts / "storage", "/tests/storage")
        found, ignored = backend.libtest_inventory([*backend.linux_container(), *storage, "--entrypoint",
                                                   "/tests/storage", backend.linux_builder().image], (),
                                                  env=backend.clean_environment())
        if backend.MINUTE_MEAN not in found - ignored:
            raise ValueError("开发验收用例未编入实际目标")
        with (backend.preparation_lock() as verify, tempfile.TemporaryDirectory() as tmp,
              tempfile.TemporaryDirectory() as proof_dir):
            sources = Path(tmp).resolve(strict=True) / "current"
            sources.mkdir(mode=0o700)
            minute_inputs(namespace, destination, sources)
            backend.verify_linux_endpoints(launcher, verify)
            config = json.loads(backend.role_record(root / "business.json"))
            issuer = json.loads(backend.role_record(root / "issuer.json"))
            backend.require_direct_database(config)
            database = "oa61m_" + namespace.replace("-", "") + "_test"
            keys = {"ONLYALPHA_" + k for k in backend.DATABASE_FIELDS}
            keys.update(("ONLYALPHA_CLICKHOUSE_INGEST_USER", "ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD"))
            if (set(config) != keys or config["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"] != namespace
                    or issuer["semantic_store_id"] != namespace or issuer["database"] != database
                    or config["ONLYALPHA_POSTGRES_DATABASE"] != database or config["ONLYALPHA_CLICKHOUSE_DATABASE"] != database
                    or backend.login(issuer["dsn"], database) != database[:-5] + "_issuer"
                    or backend.postgres_fields(issuer["dsn"])["host"] != "127.0.0.1"
                    or backend.postgres_fields(issuer["dsn"])["port"] != "25433"):
                raise ValueError("授权与当前隔离配对不一致")
            # Docker 自动创建的 /artifacts 由 root 持有，不能作为私有构建证明目录。
            # 单独只读交付六份证据，执行文件和探针仍走各自的固定挂载。
            proof = Path(proof_dir).resolve(strict=True)
            backend.private_directory(proof)
            for name in (*originals, "source-snapshot.json", "cargo-lock.txt", "cargo-closure.txt", "rustc-version.txt"):
                data = backend.role_record(artifacts / name, 8 * backend.MIB)
                with os.fdopen(os.open(proof / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o400), "wb") as stream:
                    stream.write(data)
                if backend.role_record(proof / name, 8 * backend.MIB) != data:
                    raise ValueError("构建证明复制不完整")
            if previous is not None:
                if not re.fullmatch(backend.UUID4_TEXT, previous):
                    raise ValueError("原激活命令必须是 UUID4")
                config["ONLYALPHA_TEST_PREVIOUS_ACTIVATION"] = previous
            config.update(ONLYALPHA_SEMANTIC_STORE_ROOT="/business/semantic",
                          ONLYALPHA_LINUX_RESEARCH_BIN_A="/artifacts/OnlyAlpha-A",
                          ONLYALPHA_OPERATOR_SUBJECT_ID="onlyalpha-storage-operator",
                          ONLYALPHA_NATIVE_BUILD_PROOF="/proof/handoff-A.json",
                          ONLYALPHA_BACKTEST_MARKET_WASM="/artifacts/spot-probe.wasm",
                          ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION=generation,
                          ONLYALPHA_SOURCE_INSTALLATIONS="/sources",
                          ONLYALPHA_BINANCE_SPOT_EXCHANGE_INFO_PATH="/sources/binance.spot.market_data/input/exchange_info")
            common = backend.runtime_mounts(artifacts, "A") + backend.linux_mount(approved, "/run/onlyalpha-approved")
            mounts = backend.linux_mount(root / "files", "/business", writable=True) + backend.linux_mount(sources, "/sources")
            mounts += backend.linux_mount(sources.parent / "previous", "/previous")
            mounts += backend.linux_mount(proof, "/proof")
            launch = [*backend.linux_mount(launcher.files[launcher.executable], "/tests/launch"),
                      "--entrypoint", "/tests/launch", backend.linux_builder().image]
            command = [*backend.linux_container(loopback=True), "-i", *storage, *common, *mounts, *launch,
                       "--test-threads=1", "--exact", backend.MINUTE_MEAN, "--format", "pretty", "--color", "never"]
            build.verify()
            launcher.verify()
            verify()
            with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  env=backend.clean_environment(), bufsize=0) as process:
                output = minute_exchange(process, config, generation, root, common, launch, verify)
            for name, digest in actual.items():
                backend.target_digest(artifacts / name, digest)
            launcher.verify()
            build.verify()
            return backend.named_result(output, 0, {backend.MINUTE_MEAN}, found)


def run() -> int:
    check_inventory()
    tests = {
        "http::client::tests::submission_timeout_keeps_the_original_outcome_unknown",
        "http::service::tests::listens_once_and_rejects_invalid_wire_requests",
        "http::service::tests::strict_grants_and_exact_protocol_values",
    }
    return (backend.run_backend_tests("lib", None, lib_cases=tests)
            or backend.run_backend_tests("api", None, functional=True))
