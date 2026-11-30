use super::*;
use crate::trading::backtest::{CompletedCallbackBacktest, finite_playback::fixture};

struct Run {
    fixture: fixture::Fixture,
    policy: fixture::Policy,
    completed: CompletedCallbackBacktest,
}

impl Run {
    fn new(cash: &str, denied: bool) -> Self {
        let fixture = fixture::parts(cash, denied, &["1.00", "5.00", "8.00"]);
        let policy = fixture::Policy {
            cfg: fixture.policy.cfg.clone(),
            denied,
        };
        let completed = fixture.run().unwrap();
        assert_eq!(
            completed.session().economic_result()["execution"]["trade_count"],
            if denied { 0 } else { 1 }
        );
        Self {
            fixture,
            policy,
            completed,
        }
    }

    fn verify(
        &self,
        facts: &[Value],
        economic: &Value,
        curve: &[Value],
        points: &[Value],
        venue: &CompletedMemoryVenue,
    ) -> Result<(), Error> {
        super::super::verify_callback_backtest(
            &self.fixture.request(),
            &self.policy,
            self.completed.execution_binding(),
            self.completed.binding(),
            &facts.iter().collect::<Vec<_>>(),
            &curve.iter().collect::<Vec<_>>(),
            economic,
            points,
            self.completed.baseline(),
            venue,
        )
    }
}

#[test]
fn opening_requires_the_first_observed_acceptance_and_trade_verbatim() {
    let sample = Run::new("100.00", false);
    let run = &sample.completed;
    for index in [0, 1] {
        let mut facts = run.execution_facts().to_vec();
        let opening = facts
            .iter_mut()
            .find(|row| row["family"] == "OPEN" && row["body"]["status"] == "FILLED")
            .unwrap();
        let retained = &mut opening["body"]["venue_facts"][index];
        let original = Fact::decode(retained).unwrap();
        retained["update_id"] = json!("OTHER-OBSERVATION");
        let changed = Fact::decode(retained).unwrap();
        assert_eq!(original.identity(), changed.identity());
        assert_eq!(original.fingerprint(), changed.fingerprint());
        assert_ne!(original.record(), changed.record());
        assert_eq!(
            sample
                .verify(
                    &facts,
                    run.session().economic_result(),
                    run.close_curve(),
                    run.session().equity_points(),
                    run.venue()
                )
                .unwrap_err()
                .0,
            "BACKTEST_REPLAY_FINITE_OPEN"
        );
    }
}

#[test]
fn economic_fill_requires_its_own_original_even_when_both_transcripts_agree() {
    let sample = Run::new("100.00", false);
    let run = &sample.completed;
    let mut facts = run.execution_facts().to_vec();
    let mut economic = run.session().economic_result().clone();
    let accepted = facts
        .iter()
        .find(|row| row["body"]["input"]["op"] == "ACCEPT")
        .unwrap()["body"]["input"]["broker_record"]
        .clone();
    let body = &mut facts
        .iter_mut()
        .find(|row| row["body"]["input"]["op"] == "FILL")
        .unwrap()["body"];
    assert_eq!(
        body["input"]["broker_record"]["payload"]["order"],
        accepted["payload"]["order"]
    );
    body["input"]["broker_record"] = accepted;
    body["transaction"] = json!(format!("ETX-{}", hash(&body["input"])));
    let index = body["sequence"].as_u64().unwrap() as usize - 1;
    economic["facts"][index]["input"] = body["input"].clone();
    economic["facts"][index]["transaction"] = body["transaction"].clone();
    assert_eq!(
        sample
            .verify(
                &facts,
                &economic,
                run.close_curve(),
                run.session().equity_points(),
                run.venue()
            )
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FINITE_EXECUTION_RELATION"
    );
}

#[test]
fn close_curve_and_equity_points_must_match_the_replayed_account() {
    let sample = Run::new("100.00", false);
    let run = &sample.completed;
    let mut curve = run.close_curve().to_vec();
    let mut points = run.session().equity_points().to_vec();
    for row in curve.iter_mut().chain(&mut points) {
        row["nav"] = json!("12345.00");
    }
    assert_eq!(
        sample
            .verify(
                run.execution_facts(),
                run.session().economic_result(),
                &curve,
                &points,
                run.venue()
            )
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FINITE_ECONOMIC_REPLAY"
    );
}

#[test]
fn empty_broker_protocol_still_requires_the_frozen_venue() {
    let sample = Run::new("100.00", true);
    let run = &sample.completed;
    let other = Run::new("200.00", true);
    assert!(run.venue().protocol_records().is_empty());
    assert!(other.completed.venue().protocol_records().is_empty());
    assert_ne!(
        run.execution_binding().record()["venue"]["source"],
        other.completed.execution_binding().record()["venue"]["source"]
    );
    assert_eq!(
        sample
            .verify(
                run.execution_facts(),
                run.session().economic_result(),
                run.close_curve(),
                run.session().equity_points(),
                other.completed.venue()
            )
            .unwrap_err()
            .0,
        "BACKTEST_REPLAY_FINITE_VENUE_BINDING"
    );
}
