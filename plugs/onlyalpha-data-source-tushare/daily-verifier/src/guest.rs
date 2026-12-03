use crate::{day, wire::*};
struct Verifier;
impl Guest for Verifier {
    fn day_queries_v1(config: Configuration, input: DayHistory) -> Option<Vec<DailyQuery>> {
        let Configuration::HistoricalDay(config) = config else {
            return None;
        };
        day::queries(&config, &input)
    }
    fn replay_day_v1(
        config: Configuration,
        input: DayHistory,
        observed: Vec<DailyObservation>,
        at: Instant,
    ) -> Option<DailyResult> {
        let Configuration::HistoricalDay(config) = config else {
            return None;
        };
        day::replay(&config, &input, observed, &at)
    }
}
onlyalpha_wasm_guest::source_daily::export!(Verifier with_types_in onlyalpha_wasm_guest::source_daily);
