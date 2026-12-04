use super::*;
use onlyalpha_domain::{
    calendar::{
        OnlyTradingCalendar, OnlyTradingCalendarInput, OnlyTradingSession, OnlyTradingSessionInput,
    },
    enums::{OnlyCurrencyType, OnlySecurityStatus, OnlySessionType},
    time::{OnlyTimeZone, OnlyTradingDay, OnlyUtcDateTime},
    value::OnlyCurrency,
};
use std::collections::BTreeSet;

fn utc(value: &str) -> OnlyTimestamp {
    OnlyTimestamp::from_datetime(value.parse::<OnlyUtcDateTime>().unwrap())
}

fn day(value: &str) -> OnlyTradingDay {
    OnlyTradingDay::new(value.parse().unwrap()).unwrap()
}

fn evidence(reference: &str) -> SourceEvidence {
    SourceEvidence {
        source: "fixture".into(),
        version: "v1".into(),
        reference: reference.into(),
    }
}

fn id(value: &str) -> OnlyInstrumentId {
    value.parse().unwrap()
}

fn calendar(
    venue: &str,
    timezone: &str,
    close: &str,
    holiday: Option<&str>,
) -> OnlyTradingCalendar {
    let session = OnlyTradingSession::new(OnlyTradingSessionInput {
        name: "regular".into(),
        opens_at: "09:00:00".parse().unwrap(),
        closes_at: close.parse().unwrap(),
        session_type: OnlySessionType::Regular,
        belongs_to_trading_day_offset: 0,
        allows_orders: true,
        allows_market_data: true,
    })
    .unwrap();
    OnlyTradingCalendar::new(OnlyTradingCalendarInput {
        calendar_id: "calendar".parse().unwrap(),
        venue_id: venue.parse().unwrap(),
        timezone: OnlyTimeZone::new(timezone).unwrap(),
        sessions: vec![session],
        holidays: holiday
            .into_iter()
            .map(|value| day(value).value())
            .collect(),
        weekend_days: vec![5, 6],
        session_profile_id: None,
        special_schedules: vec![],
        calendar_version: 1.into(),
        effective_from: None,
        effective_to: None,
    })
    .unwrap()
}

fn period(
    calendar: &OnlyTradingCalendar,
    from: OnlyTradingDay,
    through: OnlyTradingDay,
) -> ReconstitutionPeriod<'_> {
    ReconstitutionPeriod {
        calendar,
        from,
        through,
        session_types: &[OnlySessionType::Regular],
    }
}

#[test]
fn filter_distinguishes_inclusive_thresholds_and_late_data() {
    let exchange = calendar("X", "UTC", "16:00:00", None);
    let trade_day = day("2026-12-04");
    let schedule = ReconstitutionSchedule::new([period(&exchange, trade_day, trade_day)]).unwrap();
    let close = utc("2026-12-04T16:00:00Z");
    let delivered = utc("2026-12-04T16:00:01Z");
    let known_at = utc("2026-12-04T16:00:02Z");
    let effective = utc("2026-12-07T09:00:00Z");
    let starting = utc("2026-12-03T09:00:00Z");
    let currency = OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap();
    let prices = Field::ClosingPrice {
        currency: currency.clone(),
        basis: PriceBasis::Raw,
    };
    let volume = Field::Volume {
        unit: VolumeUnit::Shares,
        sessions: 1,
    };
    let cap = Field::MarketCapitalization {
        currency,
        basis: Capitalization::Total,
    };
    let industry = Field::Industry {
        taxonomy: "fixture-industry".into(),
        version: "v1".into(),
    };
    let threshold = |field: &Field, minimum: &str| Criterion::AtLeast {
        field: field.clone(),
        minimum: minimum.parse().unwrap(),
    };
    let filter = UniverseFilter::new([
        threshold(&prices, "10"),
        threshold(&volume, "1000"),
        threshold(&cap, "10000"),
        Criterion::IndustryIn {
            field: industry.clone(),
            allowed: BTreeSet::from(["tech".into()]),
        },
        Criterion::ActiveSecurity,
    ])
    .unwrap();
    let rows = [
        (
            "A.X",
            "10",
            "1000",
            "10000",
            "tech",
            OnlySecurityStatus::Active,
        ),
        (
            "B.X",
            "9.99",
            "1000",
            "10000",
            "tech",
            OnlySecurityStatus::Active,
        ),
        (
            "C.X",
            "10",
            "999",
            "10000",
            "tech",
            OnlySecurityStatus::Active,
        ),
        (
            "D.X",
            "10",
            "1000",
            "9999",
            "tech",
            OnlySecurityStatus::Active,
        ),
        (
            "E.X",
            "10",
            "1000",
            "10000",
            "other",
            OnlySecurityStatus::Active,
        ),
        (
            "F.X",
            "10",
            "1000",
            "10000",
            "tech",
            OnlySecurityStatus::Suspended,
        ),
    ];
    let decimal = |value: &str| FactValue::Decimal(value.parse().unwrap());
    let mut observations = Vec::new();
    for (symbol, p, v, m, group, status) in rows {
        for (field, value) in [
            (prices.clone(), decimal(p)),
            (volume.clone(), decimal(v)),
            (cap.clone(), decimal(m)),
            (industry.clone(), FactValue::Industry(group.into())),
            (Field::SecurityStatus, FactValue::Status(status)),
        ] {
            observations.push(Observation {
                instrument: id(symbol),
                field,
                value,
                effective_at: close.clone(),
                available_at: delivered.clone(),
                evidence: evidence("observed"),
            });
        }
    }
    let base = Universe::fixed(["E.X", "F.X", "C.X", "B.X", "A.X", "D.X", "Z.Y"].map(id));
    let anchor = Anchor {
        pool_id: "screen".into(),
        effective_at: starting.clone(),
        available_at: starting.clone(),
        members: vec![id("B.X"), id("Z.Y")],
        evidence: evidence("initial"),
    };
    let coverage = Coverage {
        effective_from: starting.clone(),
        effective_through: effective.clone(),
        known_from: starting,
        known_through: effective.clone(),
        evidence: evidence("complete"),
    };
    let previous = Universe::historical(anchor.clone(), vec![coverage.clone()], []).unwrap();
    let run = |facts: &[Observation], prior: &Universe| {
        filter.reconstitute(ReconstitutionInput {
            pool_id: "screen",
            source: "fixture",
            trigger: &schedule.at(&close)[0],
            known_at: &known_at,
            effective_at: &effective,
            base: &base,
            previous: prior,
            observations: facts,
        })
    };
    let actual = run(&observations, &previous).unwrap();
    assert_eq!(actual.adjustment.available_at, known_at);
    assert_eq!(
        actual.adjustment.adjustment,
        Adjustment::Change {
            added: vec![id("A.X")],
            removed: vec![id("B.X")]
        }
    );
    assert_eq!(
        actual
            .decisions
            .iter()
            .map(|row| row.instrument.to_string())
            .collect::<Vec<_>>(),
        ["A.X", "B.X", "C.X", "D.X", "E.X", "F.X"]
    );
    assert!(actual.decisions[0].rejected_by.is_empty());
    assert!(
        actual.decisions[1..]
            .iter()
            .all(|row| row.rejected_by.len() == 1)
    );
    observations.reverse();
    assert_eq!(run(&observations, &previous).unwrap(), actual);

    let published = Universe::historical(
        anchor.clone(),
        vec![coverage.clone()],
        [actual.adjustment.clone()],
    )
    .unwrap();
    let replayed = run(&observations, &published).unwrap();
    assert_eq!(replayed, actual);
    let replay = Universe::historical(
        anchor.clone(),
        vec![coverage.clone()],
        [actual.adjustment.clone(), replayed.adjustment],
    )
    .unwrap();
    assert_eq!(
        replay.members_at(&effective, &effective).unwrap().members(),
        [id("A.X"), id("Z.Y")]
    );
    let mut different = observations.clone();
    different
        .iter_mut()
        .find(|fact| fact.instrument == id("A.X") && fact.field == prices)
        .unwrap()
        .value = decimal("10.01");
    let changed = run(&different, &previous).unwrap().adjustment;
    assert_eq!(changed.batch_id, actual.adjustment.batch_id);
    assert!(matches!(
        Universe::historical(anchor, vec![coverage], [actual.adjustment, changed]),
        Err(UniverseError::Conflict { .. })
    ));

    observations
        .iter_mut()
        .find(|fact| fact.instrument == id("A.X") && fact.field == cap)
        .unwrap()
        .available_at = utc("2026-12-04T16:00:03Z");
    assert_eq!(
        run(&observations, &previous).unwrap_err(),
        ReconstitutionError::MissingFacts(vec![MissingFact {
            instrument: id("A.X"),
            field: cap,
        }])
    );
}

#[test]
fn schedule_uses_frozen_market_sessions_and_skips_non_trading_days() {
    let tokyo = calendar("XTKS", "Asia/Tokyo", "15:30:00", None);
    let new_york = calendar("XNYS", "America/New_York", "16:00:00", None);
    let monday = day("2026-11-30");
    let sunday = day("2026-12-06");
    let japan = period(&tokyo, monday, sunday);
    let us = period(&new_york, monday, sunday);
    let schedule = ReconstitutionSchedule::new([us, japan, japan]).unwrap();

    // 同为当地周五，东京与纽约各自收盘。周六、周日不产生事件。
    let japan_close = utc("2026-12-04T06:30:00Z");
    let us_close = utc("2026-12-04T21:00:00Z");
    assert_eq!(schedule.at(&japan_close).len(), 1);
    assert_eq!(schedule.at(&japan_close)[0].session().venue.value(), "XTKS");
    assert_eq!(schedule.at(&us_close).len(), 1);
    assert_eq!(schedule.at(&us_close)[0].session().venue.value(), "XNYS");
    assert!(schedule.at(&utc("2026-12-05T06:30:00Z")).is_empty());
    assert!(schedule.at(&utc("2026-12-06T21:00:00Z")).is_empty());

    // 同一范围内周五休市时回退至周四。只有休市和周末的区间不触发。
    let holiday = calendar("XNYS", "America/New_York", "16:00:00", Some("2026-12-04"));
    let holiday_week = period(&holiday, monday, sunday);
    let earlier = ReconstitutionSchedule::new([holiday_week]).unwrap();
    assert!(earlier.at(&us_close).is_empty());
    assert_eq!(earlier.at(&utc("2026-12-03T21:00:00Z")).len(), 1);
    let no_sessions =
        ReconstitutionSchedule::new([period(&holiday, day("2026-12-04"), sunday)]).unwrap();
    assert!(no_sessions.at(&us_close).is_empty());
    assert!(no_sessions.at(&utc("2026-12-03T21:00:00Z")).is_empty());
    assert!(ReconstitutionSchedule::new([us, holiday_week]).is_err());
    let friday = day("2026-12-04");
    assert!(
        ReconstitutionSchedule::new([
            period(&new_york, friday, sunday),
            period(&holiday, friday, sunday),
        ])
        .is_err()
    );
}
