use std::array;

use bigdecimal::{RoundingMode, Zero};

use super::super::{
    Cell, Decimal, Error, MAX_COMPOSITION_SCALE, MAX_INPUT_DIGITS, PRECISION, Result, add, div,
    mul, round, sub,
};
use super::decimal_transcendentals::{angle_degrees, dec};

pub(super) const STATE_CELLS: usize = 33;
// The real and imaginary recurrences store products of two FIR amplitudes.
// Allow twice the working scale and decimal headroom for filter coefficients.
// At the large-magnitude end each input also has up to MAX_INPUT_DIGITS
// coefficient digits. Normalization can move those into its negative scale.
const MAX_PHASE_SCALE: i64 = 2 * MAX_COMPOSITION_SCALE + 4 * PRECISION as i64;
const MAX_PHASE_MAGNITUDE_SCALE: i64 = MAX_PHASE_SCALE + 2 * MAX_INPUT_DIGITS as i64;

fn bound_phase_state(value: Decimal) -> Decimal {
    let value = round(value);
    let (_, scale) = value.as_bigint_and_exponent();
    if scale > MAX_PHASE_SCALE {
        value
            .with_scale_round(MAX_PHASE_SCALE, RoundingMode::HalfEven)
            .normalized()
    } else {
        value.normalized()
    }
}

#[derive(Clone, Debug, Default)]
struct HilbertFir {
    history: [Decimal; 6],
}

impl HilbertFir {
    fn advance(&mut self, input: &Decimal, adjustment: &Decimal) -> Decimal {
        let a = dec(962, 4);
        let b = dec(5769, 4);
        let immediate_and_six = mul(&a, &sub(input, &self.history[0]));
        let two_and_four = mul(&b, &sub(&self.history[4], &self.history[2]));
        self.history.rotate_left(1);
        self.history[5] = bound_phase_state(input.clone());
        mul(&add(&immediate_and_six, &two_and_four), adjustment)
    }
}

/// Ehlers adaptive Hilbert phase difference in degrees over a pre-smoothed series.
#[derive(Clone, Debug, Default)]
pub(in crate::algebra) struct Phase {
    active: bool,
    filters: [HilbertFir; 4],
    in_phase_lag: [Decimal; 3],
    previous_i: Decimal,
    previous_q: Decimal,
    real: Decimal,
    imaginary: Decimal,
    period: Decimal,
    previous_phase: Decimal,
}

fn smooth(input: &Decimal, previous: &Decimal) -> Decimal {
    bound_phase_state(add(&mul(&dec(2, 1), input), &mul(&dec(8, 1), previous)))
}

impl Phase {
    pub(super) fn step(&mut self, input: &Cell) -> Result<Cell> {
        let Some(input) = input else {
            *self = Self::default();
            return Ok(None);
        };
        self.active = true;
        let adjustment = add(&mul(&dec(75, 3), &self.period), &dec(54, 2));
        let detrended = self.filters[0].advance(input, &adjustment);
        let quadrature = self.filters[1].advance(&detrended, &adjustment);
        let in_phase = self.in_phase_lag[0].clone();
        self.in_phase_lag.rotate_left(1);
        self.in_phase_lag[2] = bound_phase_state(detrended);
        let advanced_i = self.filters[2].advance(&in_phase, &adjustment);
        let advanced_q = self.filters[3].advance(&quadrature, &adjustment);
        let i = smooth(&sub(&in_phase, &advanced_q), &self.previous_i);
        let quadrature_smoothed = smooth(&add(&quadrature, &advanced_i), &self.previous_q);
        let phase = if in_phase.is_zero() {
            Decimal::zero()
        } else {
            angle_degrees(&quadrature, &in_phase)?
        };
        let delta = sub(&self.previous_phase, &phase);
        self.previous_phase = bound_phase_state(phase);

        self.real = smooth(
            &add(
                &mul(&i, &self.previous_i),
                &mul(&quadrature_smoothed, &self.previous_q),
            ),
            &self.real,
        );
        self.imaginary = smooth(
            &sub(
                &mul(&i, &self.previous_q),
                &mul(&quadrature_smoothed, &self.previous_i),
            ),
            &self.imaginary,
        );
        self.previous_i = i;
        self.previous_q = quadrature_smoothed;
        let mut period = self.period.clone();
        if !self.real.is_zero() && !self.imaginary.is_zero() {
            let angle = angle_degrees(&self.imaginary, &self.real)?;
            period = if angle > 0 {
                div(&Decimal::from(360), &angle)?
            } else {
                Decimal::from(0)
            };
        }
        period = period
            .min(mul(&dec(15, 1), &self.period))
            .max(mul(&dec(67, 2), &self.period))
            .clamp(Decimal::from(6), Decimal::from(50));
        self.period = smooth(&period, &self.period);
        Ok(Some(delta))
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.active
    }

    pub(super) fn checkpoint(&self) -> Vec<Cell> {
        if self.is_empty() {
            return Vec::new();
        }
        self.filters
            .iter()
            .flat_map(|filter| filter.history.iter())
            .chain(self.in_phase_lag.iter())
            .chain([
                &self.previous_i,
                &self.previous_q,
                &self.real,
                &self.imaginary,
                &self.period,
                &self.previous_phase,
            ])
            .cloned()
            .map(Some)
            .collect()
    }

    pub(super) fn restore(&mut self, columns: &[Cell]) -> Result<()> {
        if columns.is_empty() {
            *self = Self::default();
            return Ok(());
        }
        let values: &[Cell; STATE_CELLS] = columns.try_into().map_err(|_| Error::InvalidInputs)?;
        for cell in values {
            let value = cell.as_ref().ok_or(Error::InvalidInputs)?;
            let (_, scale) = value.as_bigint_and_exponent();
            if value.digits() > PRECISION
                || !(-MAX_PHASE_MAGNITUDE_SCALE..=MAX_PHASE_SCALE).contains(&scale)
            {
                return Err(Error::InvalidInputs);
            }
        }
        let at = |index: usize| {
            values[index]
                .as_ref()
                .expect("validated phase state")
                .clone()
        };
        let period = at(31);
        let previous_phase = at(32);
        if period < dec(12, 1) || period > 50 || previous_phase.abs() > 90 {
            return Err(Error::InvalidInputs);
        }
        *self = Self {
            active: true,
            filters: array::from_fn(|filter| HilbertFir {
                history: array::from_fn(|index| at(filter * 6 + index)),
            }),
            in_phase_lag: array::from_fn(|index| at(24 + index)),
            previous_i: at(27),
            previous_q: at(28),
            real: at(29),
            imaginary: at(30),
            period,
            previous_phase,
        };
        Ok(())
    }
}
