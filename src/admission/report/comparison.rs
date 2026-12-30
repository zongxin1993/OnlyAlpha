//! 逐个复核发布，按收盘时间并集分页。各序列缺口保留 null，不能沿用上一次估值。
use super::*;

pub(super) struct Request<'a> {
    runs: Vec<Reference<'a>>,
    limit: usize,
    after: usize,
    cursor: Option<&'a str>,
}

impl<'a> Request<'a> {
    pub(super) fn parse(body: &'a Value) -> Result<Self> {
        exact_fields(body, &["runs", "limit", "cursor"])?;
        let list = body["runs"]
            .as_array()
            .filter(|v| (2..=8).contains(&v.len()))
            .ok_or(Error::Invalid)?;
        let runs = list.iter().map(reference).collect::<Result<Vec<_>>>()?;
        if runs
            .iter()
            .map(|r| r.run.as_str())
            .collect::<BTreeSet<_>>()
            .len()
            != runs.len()
        {
            return Err(Error::Invalid);
        }
        let (limit, cursor, after) = page_arguments(body)?;
        Ok(Self {
            runs,
            limit,
            cursor,
            after,
        })
    }

    fn token(&self, after: usize) -> Result<String> {
        let ordered = self
            .runs
            .iter()
            .map(|r| (r.run.as_str(), r.fingerprint))
            .collect::<Vec<_>>();
        let hash = canonical(&json!([
            "BACKTEST_CLOSE_UNION_V1",
            ordered,
            self.limit,
            after
        ]))?
        .1;
        Ok(format!("{after}.{hash}"))
    }

    fn validate(&self) -> Result<()> {
        if let Some(token) = self.cursor
            && token != self.token(self.after)?
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) async fn read(
        &self,
        settings: &PostgresSettings,
        subject: &AuthenticatedSubject,
        manager: &MemoryManager,
    ) -> std::result::Result<Value, Value> {
        self.validate().map_err(admission_error)?;
        let mut reports = Vec::with_capacity(self.runs.len());
        for r in &self.runs {
            reports.push(
                details(
                    settings,
                    subject,
                    r,
                    manager,
                    Some((self.after, self.limit)),
                )
                .await?,
            );
        }
        for (report, r) in reports.iter().zip(&self.runs) {
            recheck(subject, r, &report.value).await?;
        }
        self.render(reports).map_err(admission_error)
    }

    pub(super) fn render(&self, mut reports: Vec<Detail>) -> Result<Value> {
        let n = self.runs.len();
        if reports.len() != n {
            return Err(Error::Corrupt);
        }
        let mut axis = BTreeMap::new();
        let mut ranges = Vec::with_capacity(n);
        let mut series = Vec::with_capacity(n);
        let mut same = true;
        for i in 0..n {
            let differences = input_differences(&reports[0], &reports[i])?;
            same &= differences.is_empty();
            let detail = &mut reports[i];
            let stats = &detail.value["statistics"];
            let reference = &self.runs[i];
            if stats["run_id"] != reference.run.as_str()
                || stats["publication_fingerprint"] != reference.fingerprint
            {
                return Err(Error::Corrupt);
            }
            let mut scan = detail.risk.take().ok_or(Error::MissingEvidence)?;
            ranges.push((scan.first, scan.last));
            for (key, point) in scan.points {
                let timestamp = text(&point["timestamp_ns"]).map_err(|_| Error::Corrupt)?;
                let (time, row) = axis
                    .entry(key)
                    .or_insert_with(|| (timestamp.to_owned(), vec![Value::Null; n]));
                if time != timestamp || !row[i].is_null() || key <= self.after {
                    return Err(Error::Corrupt);
                }
                row[i] = point;
            }
            scan.summary["input_differences"] = json!(differences);
            series.push(scan.summary);
        }
        let (total, offset) = union_size(&ranges, self.after)?;
        if !offset.is_multiple_of(self.limit) || offset >= total {
            return Err(Error::Conflict);
        }
        // 每个序列最多取下一页。全局前 limit 个时刻必定包含在这些候选点内。
        let mut last = self.after;
        let mut items = Vec::with_capacity(self.limit);
        for (key, (timestamp, points)) in axis.into_iter().take(self.limit) {
            for (point, &(start, end)) in points.iter().zip(&ranges) {
                if (start..=end).contains(&key) == point.is_null() {
                    return Err(Error::MissingEvidence);
                }
            }
            items.push(json!({"timestamp_ns":timestamp,"points":points}));
            last = key;
        }
        if items.len() != (total - offset).min(self.limit) {
            return Err(Error::MissingEvidence);
        }
        let next = (offset + items.len() < total)
            .then(|| self.token(last))
            .transpose()?;
        for (entry, detail) in series.iter_mut().zip(reports) {
            entry["details"] = detail.value;
        }
        Ok(
            json!({"same_inputs":same,"series":series,"items":items,"next_cursor":next,
            "offset":offset.to_string(),"total":total.to_string()}),
        )
    }
}

// 每份发布已经逐根核对完整的分钟网格。只合并至多八个闭区间，跳过未覆盖的时段。
fn union_size(ranges: &[(usize, usize)], after: usize) -> Result<(usize, usize)> {
    if after != 0
        && !ranges
            .iter()
            .any(|&(start, end)| (start..=end).contains(&after))
    {
        return Err(Error::Conflict);
    }
    let mut ordered = ranges.to_vec();
    ordered.sort_unstable();
    let (mut last, mut total, mut offset) = (0, 0, 0);
    for (first, end) in ordered {
        if first == 0 || end < first {
            return Err(Error::Corrupt);
        }
        let before = last.max(first - 1);
        total += end.saturating_sub(before);
        offset += end.min(after).saturating_sub(before);
        last = last.max(end);
    }
    Ok((total, offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn query() -> Value {
        let ids = [
            "0458000f-9248-4bfd-8bfb-96e2c7e9dc36",
            "634293c9-1b31-4466-b567-319b4de067b4",
            "1c1dd957-907f-4a3d-b0f3-8798c2d9a1ed",
        ];
        json!({"runs":ids.map(|id|json!({"run_id":id,"publication_fingerprint":"a".repeat(64)})),"limit":2,"cursor":null})
    }
    fn samples(request: &Request<'_>) -> Vec<Detail> {
        [(4, 5), (1, 4), (8, 8)]
            .into_iter()
            .cycle()
            .zip(&request.runs)
            .map(|((first, last), r)| {
                let mut d = super::super::tests::sample();
                let s = &mut d.value["statistics"];
                s["run_id"] = json!(r.run.as_str());
                s["publication_fingerprint"] = json!(r.fingerprint);
                s["start_ns"] = json!((first - 1).to_string());
                s["end_ns"] = json!(last.to_string());
                s["bar_count"] = json!((last - first + 1).to_string());
                d.risk = Some(publication::CurveRisk {
                    first,
                    last,
                    summary: json!({}),
                    points: (first..=last)
                        .filter(|&k| k > request.after)
                        .take(request.limit)
                        .map(|k| (k, json!({"timestamp_ns":k.to_string(),"nav":"100"})))
                        .collect(),
                });
                d
            })
            .collect()
    }
    #[test]
    fn union_pages_preserve_gaps_overlaps_and_request_order() {
        let mut body = query();
        let mut times = Vec::new();
        for page in 0..3 {
            let req = Request::parse(&body).unwrap();
            req.validate().unwrap();
            let v = req.render(samples(&req)).unwrap();
            assert_eq!(v["same_inputs"], false);
            assert_eq!(v["total"], "6");
            assert_eq!(v["offset"], (page * 2).to_string());
            for item in v["items"].as_array().unwrap() {
                let k = count(&item["timestamp_ns"]).unwrap();
                times.push(k);
                for (i, covered) in [(4..=5).contains(&k), k <= 4, k == 8]
                    .into_iter()
                    .enumerate()
                {
                    assert_ne!(item["points"][i].is_null(), covered);
                }
            }
            body["cursor"] = v["next_cursor"].clone();
        }
        assert_eq!(times, [1, 2, 3, 4, 5, 8]);
        assert!(body["cursor"].is_null());
    }

    #[test]
    fn each_series_and_cursor_must_match_all_original_publications() {
        let mut body = query();
        let req = Request::parse(&body).unwrap();
        let mut broken = samples(&req);
        broken[1].risk.as_mut().unwrap().points.remove(0);
        assert_eq!(req.render(broken), Err(Error::MissingEvidence));
        assert_eq!(union_size(&[(1, 5), (8, 9)], 7), Err(Error::Conflict));
        body["cursor"] = json!(req.token(2).unwrap());
        for field in ["publication_fingerprint", "limit", "order"] {
            let mut changed = body.clone();
            match field {
                "order" => changed["runs"].as_array_mut().unwrap().swap(0, 1),
                "limit" => changed["limit"] = json!(1),
                _ => changed["runs"][2][field] = json!("f".repeat(64)),
            }
            assert_eq!(
                Request::parse(&changed).unwrap().validate(),
                Err(Error::Conflict)
            );
        }
        let mut dup = body.clone();
        dup["runs"][1]["run_id"] = dup["runs"][0]["run_id"].clone();
        assert!(Request::parse(&dup).is_err());
        for n in [1, 8, 9] {
            let runs = (0..n)
                .map(|i| {
                    json!({
                        "run_id":format!("0458000f-9248-4bfd-8bfb-96e2c7e9dc3{i}"),
                        "publication_fingerprint":"b".repeat(64)
                    })
                })
                .collect::<Vec<_>>();
            let body = json!({"runs":runs,"limit":128,"cursor":null});
            if n == 8 {
                let request = Request::parse(&body).unwrap();
                let result = request.render(samples(&request)).unwrap();
                assert_eq!(result["series"].as_array().unwrap().len(), 8);
                assert_eq!(result["items"][0]["points"].as_array().unwrap().len(), 8);
                assert_eq!(
                    result["series"][7]["details"]["statistics"]["run_id"],
                    runs[7]["run_id"]
                );
                continue;
            }
            assert!(Request::parse(&body).is_err());
        }
    }
}
