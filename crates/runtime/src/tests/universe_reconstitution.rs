use super::*;
use onlyalpha_domain::{
    calendar::{
        OnlyTradingCalendar, OnlyTradingCalendarInput, OnlyTradingSession, OnlyTradingSessionInput,
    },
    enums::{OnlySecurityStatus, OnlySessionType},
    time::{OnlyTimeZone, OnlyTradingDay, OnlyUtcDateTime},
};
use onlyalpha_universe::{
    Adjustment, Criterion, FactValue, Field, ReconstitutionPeriod, SourceEvidence,
};

#[test]
fn runtime_reconstitutes_only_the_venue_close_from_its_frozen_calendar() {
    let session = OnlyTradingSession::new(OnlyTradingSessionInput {
        name: "regular".into(),
        opens_at: "09:00:00".parse().unwrap(),
        closes_at: "15:30:00".parse().unwrap(),
        session_type: OnlySessionType::Regular,
        belongs_to_trading_day_offset: 0,
        allows_orders: true,
        allows_market_data: true,
    })
    .unwrap();
    let calendar = OnlyTradingCalendar::new(OnlyTradingCalendarInput {
        calendar_id: "calendar".parse().unwrap(),
        venue_id: "XTKS".parse().unwrap(),
        timezone: OnlyTimeZone::new("Asia/Tokyo").unwrap(),
        sessions: vec![session],
        holidays: vec![],
        weekend_days: vec![5, 6],
        session_profile_id: None,
        special_schedules: vec![],
        calendar_version: 1.into(),
        effective_from: None,
        effective_to: None,
    })
    .unwrap();
    let from = OnlyTradingDay::new("2026-12-04".parse().unwrap()).unwrap();
    let through = OnlyTradingDay::new("2026-12-06".parse().unwrap()).unwrap();
    let schedule = ReconstitutionSchedule::new([ReconstitutionPeriod {
        calendar: &calendar,
        from,
        through,
        session_types: &[OnlySessionType::Regular],
    }])
    .unwrap();
    let instant =
        |text: &str| OnlyTimestamp::from_datetime(text.parse::<OnlyUtcDateTime>().unwrap());
    let close = instant("2026-12-04T06:30:00Z");
    let known = instant("2026-12-04T06:30:02Z");
    let effective = instant("2026-12-07T00:00:00Z");
    let weekend = instant("2026-12-05T06:30:00Z");
    let instrument: onlyalpha_domain::identifiers::OnlyInstrumentId = "A.XTKS".parse().unwrap();
    let base = Universe::fixed([instrument.clone()]);
    let previous = Universe::fixed([]);
    let filter = UniverseFilter::new([Criterion::ActiveSecurity]).unwrap();
    let observations = [Observation {
        instrument: instrument.clone(),
        field: Field::SecurityStatus,
        value: FactValue::Status(OnlySecurityStatus::Active),
        effective_at: close.clone(),
        available_at: known.clone(),
        evidence: SourceEvidence {
            source: "fixture".into(),
            version: "1".into(),
            reference: "active".into(),
        },
    }];
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let run = |close: &OnlyTimestamp| {
        runtime
            .reconstitute_universe(
                &schedule,
                &filter,
                UniverseReconstitution {
                    pool_id: "pool",
                    source: "fixture",
                    close,
                    known_at: &known,
                    effective_at: &effective,
                    base: &base,
                    previous: &previous,
                    observations: &observations,
                },
            )
            .unwrap()
    };
    assert!(run(&weekend).is_empty());
    let batches = run(&close);
    assert_eq!(batches.len(), 1);
    assert_eq!(
        batches[0].adjustment.adjustment,
        Adjustment::Change {
            added: vec![instrument],
            removed: Vec::new()
        },
    );
    assert_eq!(batches[0].adjustment.available_at, known);
}
