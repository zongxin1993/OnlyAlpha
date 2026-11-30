use super::super::{Cell, Decimal, Result, add, bound_recurrence_state, div, mean, mul, q, round};

pub(in crate::algebra) fn step(
    period: &usize,
    seed: &mut Vec<Decimal>,
    prior: &mut Cell,
    x: &Decimal,
) -> Result<Cell> {
    if let Some(prev) = prior {
        let num = add(&mul(prev, &Decimal::from((*period - 1) as u64)), x);
        let next = div(&num, &Decimal::from(*period as u64))?;
        let out = q(next.clone())?;
        *prior = Some(bound_recurrence_state(next));
        Ok(Some(out))
    } else {
        let mut next_seed = seed.clone();
        next_seed.push(round(x.clone()));
        if next_seed.len() < *period {
            *seed = next_seed;
            Ok(None)
        } else {
            let refs: Vec<&Decimal> = next_seed.iter().collect();
            let seeded = mean(&refs)?;
            let out = q(seeded.clone())?;
            seed.clear();
            *prior = Some(bound_recurrence_state(seeded));
            Ok(Some(out))
        }
    }
}
