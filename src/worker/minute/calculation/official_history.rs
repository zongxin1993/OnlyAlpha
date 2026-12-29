//! 已留存的 BTCUSDT 日档。行情和结算来自官方原件，观察时钟、费率模型和策略参数受控。
//! 仅供离线回测测试，不提供来源授权、安装或签发。
use super::{TIMING, Value, json, sha256_hex};
use onlyalpha_data_source_binance::{
    reference_capture::read_json,
    spot_archive::{OfficialSpotDayPins, SpotMinuteArchive},
    spot_normalize,
    usdm_archive::{OfficialUsdmDayPins, UsdmArchiveKind, UsdmMinuteArchive},
    usdm_funding_replay::OfficialFundingHistory,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::FundingTiming, instrument::OnlyInstrument, market::OnlyBar,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-data/crypto-backtest");
const DAY_MS: i64 = 86_400_000;
pub(crate) const VERSION: &str = "official-minute-usdm-2026-12-01-v1";

// 依次固定日档清单和含左右邻的资金费整页。六份响应的分页与游标由插件独立核对。
const PINS: [(&str, &str); 5] = [
    (
        "9573ac6768bd7b737a3023bb5d424348544a7431b72a5c6bc13f55519df2f7ce",
        "480fb0679d7953eba1593cc3368e7e4d945072ed5ef03eaef431f2b42db7eed5",
    ),
    (
        "fe27ddbee744d3505197fbef909ca52d089623b73a5c204673ac039a89bf3b4d",
        "0ccbbfb399f328608156c6b0d0dfa114234aa850cd6737de8889e4109a59c669",
    ),
    (
        "b6a9854b1b976f48cf48096c41f3aa69af583fd4eaaca8621aab318ebc1bf904",
        "1523351cc2ef3597643ef37a77d8bc15890d4423db7929fb6d7b7ea4f8f7d075",
    ),
    (
        "3e0e48e96f428a9897f1ceb91f1d454a016633302f0f10f9e3d7f283f08c885c",
        "6f3b6ed92fb8c021d95a8542b4d2699cefe3c6a6e0725577ae737ce2912776d4",
    ),
    (
        "b352d2db8affeb86ed66a5918b2d293fe1e56e79bf65b19fdf52943371e1b29d",
        "eeb8ea97680dd46122395c0417043384aafad61069cf663d3d11e3708e586baa",
    ),
];

struct Day {
    dir: PathBuf,
    manifest: Value,
    start: i64,
    end: i64,
    funding_sha: &'static str,
}

fn days() -> impl Iterator<Item = Day> {
    PINS.into_iter().enumerate().map(|(i, (pin, funding_sha))| {
        let date = format!("2026-12-{:02}", i + 1);
        let dir = Path::new(ROOT).join(format!("binance-{date}"));
        let path = if i == 0 {
            Path::new(ROOT).join("usdm-official-day-sources-2026-12-01.json")
        } else {
            dir.join("archives.json")
        };
        let raw = fs::read(path).unwrap();
        assert_eq!(sha256_hex(&raw), pin);
        let manifest = read_json(&raw).unwrap();
        assert_eq!(manifest["utc_day"], date);
        let start = 1_796_083_200_000 + i as i64 * DAY_MS;
        Day {
            dir,
            manifest,
            start,
            end: start + DAY_MS,
            funding_sha,
        }
    })
}

impl Day {
    fn archive(&self, role: &str) -> (Vec<u8>, Vec<u8>, &Value) {
        let dir = self.dir.join(role);
        (
            fs::read(dir.join("official-zip.body")).unwrap(),
            fs::read(dir.join("official-checksum.body")).unwrap(),
            &self.manifest["archives"][role],
        )
    }

    fn futures(&self, kind: UsdmArchiveKind) -> UsdmMinuteArchive {
        let role = match kind {
            UsdmArchiveKind::Contract => "contract",
            UsdmArchiveKind::Mark => "mark",
            UsdmArchiveKind::Index => "index",
        };
        let (zip, checksum, pin) = self.archive(role);
        UsdmMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialUsdmDayPins {
                zip_uri: pin["zip_uri"].as_str().unwrap(),
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            self.start,
            kind,
        )
        .unwrap()
    }

    fn append_funding(&self, instrument: &OnlyInstrument, rows: &mut Vec<Value>) {
        let body = fs::read(self.dir.join("funding/www-funding-rate.body")).unwrap();
        let history = OfficialFundingHistory::open(&body, self.funding_sha, "BTCUSDT").unwrap();
        let raw = read_json(&body).unwrap();
        let entries = raw.as_array().unwrap();
        assert_eq!(entries.len(), 5);
        // 左右邻仅对照原件，不得在相邻日重复结算。首笔可能晚于 UTC 零点。
        for (i, entry) in entries[1..4].iter().enumerate() {
            let slot = self.start + i as i64 * 28_800_000;
            let exact = entry["fundingTime"].as_i64().unwrap();
            assert!((slot..slot + 60_000).contains(&exact));
            let ns = exact * 1_000_000;
            let timing = FundingTiming::from_record(&json!({
                "version":1, "kind":"CONTROLLED_REPLAY", "slot_ns":slot * 1_000_000,
                "exact_ns":ns, "observed_ns":ns, "cutoff_ns":ns,
                "rule_version":TIMING,"before":[],"after":[]
            }))
            .unwrap();
            rows.push(
                history
                    .controlled_source_row(
                        instrument.specification().instrument_id(),
                        VERSION,
                        &timing,
                    )
                    .unwrap(),
            );
        }
    }
}

pub(crate) fn spot() -> Vec<OnlyBar> {
    let raw = fs::read(Path::new(ROOT).join("binance-2026-12-01/spot/exchangeInfo.json")).unwrap();
    assert_eq!(
        sha256_hex(&raw),
        "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8"
    );
    let snapshot = read_json(&raw).unwrap();
    let instrument = spot_normalize::instrument(&snapshot["symbols"][0]).unwrap();
    let mut bars = Vec::with_capacity(7200);
    for day in days() {
        let (zip, checksum, pin) = day.archive("spot");
        let archive = SpotMinuteArchive::open_official_day(
            &zip,
            &checksum,
            &OfficialSpotDayPins {
                archive_sha256: pin["zip_sha256"].as_str().unwrap(),
                checksum_sha256: pin["checksum_sha256"].as_str().unwrap(),
                member_sha256: pin["csv_sha256"].as_str().unwrap(),
            },
            day.start,
        )
        .unwrap();
        bars.extend(
            archive
                .bars(&instrument, day.start, day.end)
                .unwrap()
                .into_bars(),
        );
    }
    bars
}

pub(crate) fn usdm() -> (Vec<Value>, Value) {
    let raw = fs::read(Path::new(ROOT).join("usdm-instrument-v1.json")).unwrap();
    assert_eq!(
        sha256_hex(&raw),
        "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e"
    );
    let instrument = OnlyInstrument::from_record(&read_json(&raw).unwrap()).unwrap();
    let mut bars = Vec::with_capacity(7200);
    let mut references = json!({"MARK":[],"INDEX":[],"FUNDING":[]});
    for day in days() {
        let contract = day.futures(UsdmArchiveKind::Contract);
        bars.extend(
            contract
                .bars(&instrument, day.start, day.end)
                .unwrap()
                .iter()
                .map(OnlyBar::to_record),
        );
        for (role, kind) in [
            ("MARK", UsdmArchiveKind::Mark),
            ("INDEX", UsdmArchiveKind::Index),
        ] {
            let rows = day
                .futures(kind)
                .funding_sim_reference_rows(&instrument, day.start, day.end, VERSION, 0)
                .unwrap();
            references[role].as_array_mut().unwrap().extend(rows);
        }
        day.append_funding(&instrument, references["FUNDING"].as_array_mut().unwrap());
    }
    (bars, references)
}
