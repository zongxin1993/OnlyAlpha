//! 本人已发布的单标的研究。先核对每个来源和原件，按请求顺序对照，不重新选因子或计算标签。
use super::*;
use publication::Signals;

pub(super) enum Method<'a> {
    Analysis,
    Correlations,
    Decay,
    Compare,
    Blend(blend::Recipe<'a>),
    Configuration(blend::Recipe<'a>),
}

pub(in crate::admission) async fn recheck_study(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    attempt: &CommandId,
) -> std::result::Result<(), Value> {
    let status = publication::snapshot(subject, RunCommandKind::Research, run)
        .await
        .map_err(read_error)?;
    if status["state"] != "COMPLETED"
        || status["publication_fingerprint"] != fingerprint
        || status["attempt_id"] != attempt.as_str()
    {
        return Err(read_error(publication::Error::Mismatch));
    }
    Ok(())
}

pub(super) async fn read(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    method: Method<'_>,
    runs: &[Reference<'_>],
    manager: &MemoryManager,
) -> std::result::Result<Value, Value> {
    let mut studies = Vec::with_capacity(runs.len());
    let mut attempts = Vec::with_capacity(runs.len());
    for r in runs {
        let (study, attempt, hold) = publication::read_signals(
            subject,
            &r.run,
            r.fingerprint,
            manager,
            matches!(method, Method::Compare).then_some(settings),
        )
        .await
        .map_err(read_error)?;
        studies.push(study);
        attempts.push((attempt, hold));
    }
    let result = match (method, studies.as_slice()) {
        (Method::Analysis, [only]) => analysis(only),
        (Method::Correlations, _) => correlations(&studies),
        (Method::Decay, _) => outcomes::decay(&studies),
        (Method::Compare, [left, right]) => outcomes::compare(left, right),
        (Method::Configuration(recipe), _) => recipe.configuration(&studies),
        (Method::Blend(recipe), _) => recipe.read(settings, subject, &studies).await,
        _ => Err(Error::Invalid),
    }
    .map_err(admission_error)?;
    // 后一份原件复核期间可能发生撤权。任何一项不可见时，整份对照都不交付。
    for (r, (attempt, _hold)) in runs.iter().zip(&attempts) {
        recheck_study(subject, &r.run, r.fingerprint, attempt).await?;
    }
    Ok(result)
}

pub(in crate::admission) fn analysis(study: &Signals) -> Result<Value> {
    let mut output = study.values.distribution().map_err(|_| Error::Corrupt)?;
    output["method"] = json!("TIME_SERIES_SIGNAL_ANALYSIS_V1");
    output["publication"] = study.info.clone();
    Ok(output)
}

pub(in crate::admission) fn correlations(studies: &[Signals]) -> Result<Value> {
    let mut pairs = Vec::new();
    for (i, left) in studies.iter().enumerate() {
        for right in &studies[i + 1..] {
            let a = &left.info;
            let b = &right.info;
            let differences = outcomes::market_differences(left, right);
            let samples = if differences.is_empty() {
                left.values
                    .correlations(&right.values)
                    .map_err(|_| Error::Corrupt)?
            } else {
                json!([])
            };
            pairs.push(json!({"left_run_id":a["run_id"],"right_run_id":b["run_id"],
                "input_differences":differences,"samples":samples}));
        }
    }
    let publications = studies.iter().map(|s| &s.info).collect::<Vec<_>>();
    Ok(
        json!({"method":"TIME_SERIES_FACTOR_CORRELATIONS_V1","publications":publications,"pairs":pairs}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn study_queries_pin_every_run_and_keep_the_two_request_shapes_distinct() {
        let references = (0..9)
            .map(|i| {
                json!({
                    "run_id":format!("31e4d89f-f714-4c68-9fe7-0c453ee347b{i}"),
                    "publication_fingerprint":"b".repeat(64)
                })
            })
            .collect::<Vec<_>>();
        let single = "research_analysis";
        let group = "research_correlations";
        assert!(validate_report_query(single, &references[0]).is_ok());
        assert!(validate_report_query(group, &references[0]).is_err());
        for n in 0..=9 {
            let body = json!({"runs":references[..n]});
            assert_eq!(
                validate_report_query(group, &body).is_ok(),
                (2..=8).contains(&n)
            );
            assert!(validate_report_query(single, &body).is_err());
        }
        let mut duplicate = json!({"runs":[references[0],references[0]]});
        duplicate["runs"][1]["publication_fingerprint"] = json!("c".repeat(64));
        assert_eq!(
            validate_report_query(group, &duplicate),
            Err(Error::Invalid)
        );
        assert_eq!(
            validate_report_query("research_decay", &duplicate),
            Err(Error::Invalid)
        );
        let both = json!({"left":references[0],"right":references[1]});
        assert!(validate_report_query("compare_research", &both).is_ok());
        assert!(
            validate_report_query(
                "compare_research",
                &json!({"left":references[0],"right":references[0]})
            )
            .is_err()
        );
        assert!(validate_report_query("research_decay", &both).is_err());
        for n in 0..=9 {
            assert_eq!(
                validate_report_query("research_decay", &json!({"runs":references[..n]})).is_ok(),
                (2..=8).contains(&n)
            );
        }
        for (key, value) in [
            ("owner", json!("other")),
            ("publication_fingerprint", json!("latest")),
            ("run_id", json!("unknown")),
        ] {
            let mut entry = references[1].clone();
            entry[key] = value;
            assert!(validate_report_query(single, &entry).is_err());
            assert!(validate_report_query(group, &json!({"runs":[references[0],entry]})).is_err());
        }
    }
}
