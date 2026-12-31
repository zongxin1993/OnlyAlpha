//! 只核对固定回测与原研究发布。关联依据是策略绑定、逐段修订和精确收盘时刻。
use super::*;
use crate::admission::strategy_view::{self, View};

type Revisions = Vec<(String, i64, i64)>;

// 研究 scope.source_id 是构造身份，回测 source_id 是接入配置名。两边共用的
// 正式身份是封存的行情修订指纹，不能比较接入名或不同域的区间摘要。
fn revisions(source: &Value) -> Result<Revisions> {
    crate::market_source::recorded_parts(source)?
        .iter()
        .map(|item| {
            Ok((
                pin(&item["market_data_revision_fingerprint"])?.to_owned(),
                item["start_ns"].as_i64().ok_or(Error::Corrupt)?,
                item["end_ns"].as_i64().ok_or(Error::Corrupt)?,
            ))
        })
        .collect()
}

fn timestamp(row: &Value) -> Result<i64> {
    row["timestamp_ns"]
        .as_str()
        .and_then(|n| n.parse().ok())
        .ok_or(Error::Corrupt)
}

fn equal(a: &Value, b: &Value) -> Result<Option<bool>> {
    if a.is_null() && b.is_null() {
        return Ok(None);
    }
    if a.is_null() || b.is_null() {
        return Ok(Some(false));
    }
    let decimal = |v: &Value| {
        v.as_str()
            .and_then(|s| s.parse::<BigDecimal>().ok())
            .ok_or(Error::Corrupt)
    };
    Ok(Some(decimal(a)? == decimal(b)?))
}

fn join(
    view: &View,
    input: &Value,
    stats: &Value,
    pins: &Revisions,
    studies: &BTreeMap<&str, publication::Study>,
    mut signals: Vec<Value>,
) -> Result<Value> {
    let refs = strategy_view::references(input)?;
    view.check_aliases(&refs)?;
    let mut comparisons = Vec::new();
    let mut aligned = BTreeMap::new();
    for (alias, reference) in refs {
        let study = studies.get(alias).ok_or(Error::MissingEvidence)?;
        let [factor, parameters, graph] = view.compare_factor(alias, &study.identity)?;
        let mut info = study.summary.clone();
        let instrument = info["instrument_id"] == stats["instrument_id"];
        let window = info["start_ns"] == stats["start_ns"] && info["end_ns"] == stats["end_ns"];
        let sources = study.revisions == *pins;
        aligned.insert(
            alias,
            (
                study,
                factor && parameters && graph && instrument && window && sources,
            ),
        );
        info["alias"] = json!(alias);
        info["run_id"] = json!(reference.run.as_str());
        info["publication_fingerprint"] = json!(reference.publication);
        info["same_factor"] = json!(factor);
        info["same_parameters"] = json!(parameters);
        info["same_graph"] = json!(graph);
        info["same_instrument"] = json!(instrument);
        info["same_window"] = json!(window);
        info["same_sources"] = json!(sources);
        comparisons.push(info);
    }
    for row in &mut signals {
        let at = timestamp(row)?;
        let factors = row["factors"].as_object().ok_or(Error::Corrupt)?;
        if factors.len() != aligned.len() {
            return Err(Error::Corrupt);
        }
        let mut points = Vec::new();
        for (&alias, (study, matched)) in &aligned {
            let actual = factors.get(alias).ok_or(Error::Corrupt)?;
            let (research, same) = if *matched {
                let value = study.values.get(&at).ok_or(Error::MissingEvidence)?;
                (value, equal(actual, value)?)
            } else {
                (&Value::Null, None)
            };
            points.push(json!({"alias":alias,"backtest_value":actual,"research_value":research,"same_value":same}));
        }
        row["factors"] = Value::Array(points);
        let fields = row.as_object_mut().ok_or(Error::Corrupt)?;
        for key in [
            "lifecycle",
            "conditions",
            "management",
            "unfilled_reason",
            "order_quantity",
            "limit_price",
            "wait_ns",
        ] {
            fields.remove(key);
        }
    }
    Ok(
        json!({"all_matched":aligned.values().all(|(_,matched)|*matched),
        "comparisons":comparisons,"total":stats["bar_count"],"items":signals}),
    )
}

pub(super) async fn read(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    body: &Value,
    manager: &MemoryManager,
    page: &Page<'_>,
    original: publication::BacktestRead,
) -> std::result::Result<Value, Value> {
    let total = count(&original.statistics["bar_count"]).map_err(admission_error)?;
    if page.offset >= total {
        return Err(read_error(publication::Error::Mismatch));
    }
    let signals = original
        .signals(page.offset..page.offset.saturating_add(page.limit).min(total))
        .map_err(read_error)?;
    let timestamps = signals
        .iter()
        .map(timestamp)
        .collect::<Result<BTreeSet<_>>>()
        .map_err(admission_error)?;
    // 开始研究冷读前释放回测四成员和内存预留。后续只保留这页和少量绑定信息。
    let (binding, stats) = original.into_headers();
    let r = &page.reference;
    let (mut detail, view, source) =
        backtest::report_strategy(settings, subject, &r.run, &binding, &stats)
            .await
            .map_err(admission_error)?;
    let pins = revisions(&source).map_err(admission_error)?;
    let refs = strategy_view::references(body).map_err(admission_error)?;
    view.check_aliases(&refs).map_err(admission_error)?;
    let mut studies = BTreeMap::new();
    let mut attempts = Vec::new();
    for (&alias, reference) in &refs {
        let (study, attempt) = publication::read_study(
            subject,
            &reference.run,
            reference.publication,
            manager,
            &timestamps,
        )
        .await
        .map_err(read_error)?;
        studies.insert(alias, study);
        attempts.push((reference, attempt));
    }
    let mut result =
        join(&view, body, &stats, &pins, &studies, signals).map_err(admission_error)?;
    for (reference, attempt) in attempts {
        super::signals::recheck_study(subject, &reference.run, reference.publication, &attempt)
            .await?;
    }
    detail["statistics"] = stats.clone();
    recheck(subject, r, &detail).await?;
    result["details"] = detail;
    page.finish(&stats, result).map_err(admission_error)
}

// 行情和信号使用真实三日数据。只模拟两侧目录对同一批封存修订的引用。
#[cfg(test)]
pub(in crate::admission) fn verify_official(
    view: &View,
    input: &Value,
    studies: &mut BTreeMap<&str, publication::Study>,
) {
    let signals = crate::admission::strategy::official_signals();
    assert_eq!(signals.len(), 4320);
    let first = timestamp(&signals[0]).unwrap() - 60_000_000_000;
    let stats = json!({"instrument_id":"BTCUSDT.BINANCE","bar_count":"4320",
        "start_ns":first.to_string(),"end_ns":signals[4319]["timestamp_ns"]});
    use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};
    let parts=studies["fast"].revisions.iter().map(|(pin,start,end)|json!({
        "integration_id":"31e4d89f-f714-4c68-9fe7-0c453ee347b9","integration_revision_fingerprint":"a".repeat(64),
        "market_data_revision_fingerprint":pin,"start_ns":start,"end_ns":end
    })).collect::<Vec<_>>();
    let mut source = json!({"kind":"RECORDED_RANGE","instrument_id":stats["instrument_id"],
        "source_id":"binance.spot.market_data.live","expected_type_id":crate::integration::SPOT_TYPE,
        "environment":"GLOBAL","bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record(),
        "start_ns":first,"end_ns":timestamp(&signals[4319]).unwrap(),"parts":parts});
    let pins = revisions(&source).unwrap();
    assert_eq!(pins.len(), 3);
    let mut fills = 0;
    let mut compared = [0; 2];
    for chunk in signals.chunks(128) {
        let result = join(view, input, &stats, &pins, studies, chunk.to_vec()).unwrap();
        assert_eq!(result["all_matched"], true);
        for row in result["items"].as_array().unwrap() {
            assert!(row.get("conditions").is_none() && row.get("management").is_none());
            fills += row["trades"].as_array().unwrap().len();
            for (n, point) in row["factors"].as_array().unwrap().iter().enumerate() {
                if point["backtest_value"].is_null() {
                    assert!(point["same_value"].is_null() && point["research_value"].is_null());
                } else {
                    assert_eq!(point["same_value"], true);
                    compared[n] += 1;
                }
            }
        }
    }
    assert_eq!(compared, [4316, 4301]);
    assert_eq!(fills, 15);
    let last = signals[4319..].to_vec();
    source["parts"][1]["market_data_revision_fingerprint"] = json!("b".repeat(64));
    let other = revisions(&source).unwrap();
    let diff = join(view, input, &stats, &other, studies, last.clone()).unwrap();
    assert_eq!(diff["all_matched"], false);
    assert_eq!(diff["comparisons"][0]["same_sources"], false);
    assert!(diff["items"][0]["factors"][0]["research_value"].is_null());
    assert!(!diff["items"][0]["factors"][0]["backtest_value"].is_null());
    let mut shifted = stats.clone();
    shifted["start_ns"] = json!((first + 60_000_000_000).to_string());
    let diff = join(view, input, &shifted, &pins, studies, last.clone()).unwrap();
    assert_eq!(diff["comparisons"][1]["same_window"], false);
    assert!(diff["items"][0]["factors"][1]["same_value"].is_null());
    let at = timestamp(&last[0]).unwrap();
    let value = studies.get_mut("slow").unwrap().values.remove(&at).unwrap();
    assert_eq!(
        join(view, input, &stats, &pins, studies, last),
        Err(Error::MissingEvidence)
    );
    studies.get_mut("slow").unwrap().values.insert(at, value);
}
