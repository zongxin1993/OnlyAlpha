//! 固定发布的收盘风险和续读。每次遍历整条原曲线，只保留本次所需的候选点。
use super::{Error, Member, Result, content, ensure, pages, spot::decimal, text};
use onlyalpha_analytics::equity_change_rate;
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_json::{Value, json};

const MINUTE: i64 = 60_000_000_000;

// 将所有可表示的整分钟映射到单调正整数。零只用于首次查询，避免对负时间做无符号转换。
fn minute_key(time: i64) -> Result<usize> {
    ensure(time % MINUTE == 0)?;
    usize::try_from(time / MINUTE - i64::MIN / MINUTE + 1).map_err(|_| Error::Integrity)
}

pub(crate) struct CurveRisk {
    pub(crate) first: usize,
    pub(crate) last: usize,
    pub(crate) summary: Value,
    pub(crate) points: Vec<(usize, Value)>,
}

#[derive(Default)]
struct Minimum(Option<(OnlyDecimal, String)>);

impl Minimum {
    fn observe(&mut self, value: &OnlyDecimal, raw: &Value) -> Result<()> {
        if self.0.as_ref().is_none_or(|(old, _)| value < old) {
            self.0 = Some((value.clone(), text(raw)?.to_owned()));
        }
        Ok(())
    }
}

pub(super) fn scan(
    members: &[Member],
    stats: &Value,
    after: usize,
    limit: usize,
) -> Result<CurveRisk> {
    let count = text(&stats["bar_count"])?
        .parse::<usize>()
        .map_err(|_| Error::Integrity)?;
    let time = |name: &str| {
        text(&stats[name])?
            .parse::<i64>()
            .map_err(|_| Error::Integrity)
    };
    let start = minute_key(time("start_ns")?)?;
    let last = minute_key(time("end_ns")?)?;
    ensure(count > 0 && last.checked_sub(start) == Some(count))?;
    let initial = decimal(&stats["initial_equity"])?;
    let final_equity = decimal(&stats["final_equity"])?;
    let change = equity_change_rate(final_equity.as_big_decimal(), initial.as_big_decimal())
        .map_err(|_| Error::Integrity)?
        .map(|v| v.to_plain_string());
    let mut lowest = Minimum::default();
    let mut worst = Minimum::default();
    let (mut underwater, mut streak, mut longest) = (0usize, 0usize, 0usize);
    let mut current = start;
    let mut points = Vec::with_capacity(limit);
    pages::visit_closes(
        content(members, "close_curve")?,
        stats.get("profile").is_some(),
        count,
        0..count,
        |time, row| {
            current += 1;
            ensure(minute_key(time)? == current)?;
            let nav = decimal(&row["nav"])?;
            lowest.observe(&nav, &row["nav"])?;
            // 比较原始金额，极小的回撤即使按展示精度舍入为零仍低于高水位。
            if nav < decimal(&row["high_water_mark"])? {
                underwater += 1;
                streak += 1;
                longest = longest.max(streak);
            } else {
                streak = 0;
            }
            let depth = row.get("drawdown").ok_or(Error::Integrity)?;
            if !depth.is_null() {
                worst.observe(&decimal(depth)?, depth)?;
            }
            if current > after && points.len() < limit {
                points.push((current, pages::close_point(time, row)?));
            }
            Ok(())
        },
    )?;
    ensure(current == last)?;
    Ok(CurveRisk {
        first: start + 1,
        last,
        points,
        summary: json!({
            "total_return":change,"lowest_close_nav":lowest.0.ok_or(Error::MissingEvidence)?.1,
            "worst_close_drawdown":worst.0.map(|v|v.1),"underwater_closes":underwater.to_string(),
            "longest_underwater_closes":longest.to_string()
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::execution_history::EconomicPages;

    fn fixture(nav: &[&str]) -> (Value, Member) {
        let rows = nav.iter().enumerate().map(|(i, n)| {
            json!({"timestamp_ns":(i as i64+1)*MINUTE,
            "account_sequence":i+2,"execution_prefix":i+1,"nav":n,"high_water_mark":"100.00",
            "drawdown":match *n{"90"=>Some("-0.10000000"),"92"=>Some("-0.08000000"),_=>None}})
        });
        let stats = json!({"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,
            "start_ns":"0","end_ns":(nav.len() as i64*MINUTE).to_string(),"bar_count":nav.len().to_string(),
            "initial_equity":"100","final_equity":nav.last()});
        (
            stats,
            Member {
                key: "close_curve".to_owned(),
                descriptor: String::new(),
                content: onlyalpha_json::compact_text(&json!({"rows":EconomicPages::encode(rows)})),
            },
        )
    }

    #[test]
    fn risk_counts_the_full_window_across_pages_and_recoveries() {
        let mut nav = vec!["100"; 131];
        nav[1] = "99.999999999999";
        nav[127] = "92";
        nav[128] = "90";
        nav[130] = "92";
        let (stats, member) = fixture(&nav);
        let members = [member];
        let head = scan(&members, &stats, 0, 1).unwrap();
        let tail = scan(&members, &stats, head.first + 127, 3).unwrap();
        assert_eq!(head.summary, tail.summary);
        assert_eq!(tail.points.len(), 3);
        assert_eq!(tail.points[0].1["nav"], "90");
        assert_eq!(tail.summary["lowest_close_nav"], "90");
        assert_eq!(tail.summary["worst_close_drawdown"], "-0.10000000");
        assert_eq!(tail.summary["underwater_closes"], "4");
        assert_eq!(tail.summary["longest_underwater_closes"], "2");
        assert_eq!(
            decimal(&tail.summary["total_return"]).unwrap(),
            decimal(&json!("-0.08")).unwrap()
        );
    }

    #[test]
    fn risk_rejects_wrong_axis_and_preserves_undefined_measurements() {
        let (mut stats, member) = fixture(&["100"]);
        stats["initial_equity"] = json!("0");
        let members = [member];
        let risk = scan(&members, &stats, 0, 2).unwrap();
        assert!(risk.summary["total_return"].is_null());
        assert!(risk.summary["worst_close_drawdown"].is_null());
        stats["start_ns"] = json!(MINUTE.to_string());
        stats["end_ns"] = json!((2 * MINUTE).to_string());
        assert!(matches!(scan(&members, &stats, 0, 1), Err(Error::Mismatch)));
    }
}
