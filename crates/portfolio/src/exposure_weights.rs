//! 暴露约束的可行起点、LP 权重轴和分组量化。

use super::{
    Allocation, Budget, PortfolioError, Selected,
    capped_allocation::validate_weights,
    decimal_order,
    exact::exact_integer_divide,
    exposure_constraints::{ExposureGeometry, ExposureGroup, WeightBand},
    numeric,
};
use onlyalpha_domain::numeric::{
    OnlyDecimal, only_add, only_multiply, only_remainder, only_subtract,
};

pub(super) enum PreparedExposure {
    Fixed(Vec<OnlyDecimal>),
    Variable(ExposureWeights),
}

pub(super) struct ExposureWeights {
    pub(super) starting: Vec<OnlyDecimal>,
    pub(super) movements: Vec<(usize, OnlyDecimal)>,
    movement_caps: Vec<OnlyDecimal>,
    groups: Vec<ExposureGroup>,
}

pub(super) fn prepare(
    geometry: ExposureGeometry,
    budget: &Budget,
) -> Result<PreparedExposure, PortfolioError> {
    let ExposureGeometry { assets, groups } = geometry;
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let negative_one: OnlyDecimal = "-1".parse()?;
    if assets.iter().any(|band| band.lower > band.upper) {
        return Err(PortfolioError::Infeasible(
            "active weight band conflicts with the asset cap",
        ));
    }
    let group_bands: Vec<_> = groups
        .iter()
        .map(|group| {
            let mut lower = sum(
                group.members.iter().map(|&asset| &assets[asset].lower),
                &zero,
            )?;
            let mut upper = sum(
                group.members.iter().map(|&asset| &assets[asset].upper),
                &zero,
            )?;
            if lower < group.band.lower {
                lower = group.band.lower.clone();
            }
            if upper > group.band.upper {
                upper = group.band.upper.clone();
            }
            if lower > upper {
                return Err(PortfolioError::Infeasible(
                    "group weight band conflicts with member asset bands",
                ));
            }
            Ok(WeightBand { lower, upper })
        })
        .collect::<Result<_, PortfolioError>>()?;
    let min_total = sum(group_bands.iter().map(|band| &band.lower), &zero)?;
    let max_total = sum(group_bands.iter().map(|band| &band.upper), &zero)?;
    if budget.invested_weight < min_total || budget.invested_weight > max_total {
        return Err(PortfolioError::Infeasible(
            "group weight bands cannot fill the investment budget",
        ));
    }

    // 先为每组保留最低份额，再按规范组键和标的顺序补足容量。
    let mut remaining = only_subtract(&budget.invested_weight, &min_total)?;
    let mut starting: Vec<_> = assets.iter().map(|band| band.lower.clone()).collect();
    for (group, band) in groups.iter().zip(&group_bands) {
        let group_extra = fill(&mut remaining, &band.lower, &band.upper)?;
        let total = only_add(&band.lower, &group_extra)?;
        let minimum = sum(
            group.members.iter().map(|&asset| &assets[asset].lower),
            &zero,
        )?;
        let mut group_remaining = only_subtract(&total, &minimum)?;
        for &asset in &group.members {
            let band = &assets[asset];
            let extra = fill(&mut group_remaining, &band.lower, &band.upper)?;
            starting[asset] = only_add(&band.lower, &extra)?;
        }
        if !group_remaining.is_zero() {
            return Err(numeric("feasible group could not allocate its full weight"));
        }
    }
    if !remaining.is_zero() {
        return Err(numeric(
            "feasible groups could not allocate the investment budget",
        ));
    }

    let mut movements = Vec::new();
    let mut movement_caps = Vec::new();
    for (asset, (weight, band)) in starting.iter().zip(&assets).enumerate() {
        if weight < &band.upper {
            movements.push((asset, one.clone()));
            movement_caps.push(only_subtract(&band.upper, weight)?);
        }
        if weight > &band.lower {
            movements.push((asset, negative_one.clone()));
            movement_caps.push(only_subtract(weight, &band.lower)?);
        }
    }
    if movements.is_empty() {
        return Ok(PreparedExposure::Fixed(starting));
    }
    Ok(PreparedExposure::Variable(ExposureWeights {
        starting,
        movements,
        movement_caps,
        groups,
    }))
}

impl ExposureWeights {
    pub(super) fn constraints(
        &self,
        width: usize,
    ) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
        if width < self.movements.len() {
            return Err(numeric("exposure constraint matrix is too narrow"));
        }
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let mut coefficients = Vec::with_capacity(self.movements.len() + 2 + 2 * self.groups.len());
        let mut bounds = Vec::with_capacity(coefficients.capacity());
        let mut total = vec![zero.clone(); width];
        let mut negated_total = total.clone();
        for (column, (_, direction)) in self.movements.iter().enumerate() {
            let mut row = vec![zero.clone(); width];
            row[column] = one.clone();
            coefficients.push(row);
            bounds.push(self.movement_caps[column].clone());
            total[column] = direction.clone();
            negated_total[column] = only_subtract(&zero, direction)?;
        }
        coefficients.extend([total, negated_total]);
        bounds.extend([zero.clone(), zero.clone()]);
        for group in &self.groups {
            if group.members.is_empty() {
                continue;
            }
            let start = sum(
                group.members.iter().map(|&asset| &self.starting[asset]),
                &zero,
            )?;
            let mut row = vec![zero.clone(); width];
            let mut negated_row = row.clone();
            for (column, (asset, direction)) in self.movements.iter().enumerate() {
                if group.members.binary_search(asset).is_ok() {
                    row[column] = direction.clone();
                    negated_row[column] = only_subtract(&zero, direction)?;
                }
            }
            coefficients.extend([row, negated_row]);
            bounds.push(only_subtract(&group.band.upper, &start)?);
            bounds.push(only_subtract(&start, &group.band.lower)?);
        }
        Ok((coefficients, bounds))
    }

    pub(super) fn recover(
        &self,
        displacements: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        if displacements.len() != self.movements.len() || denominator <= &zero {
            return Err(numeric("exposure solution has an invalid shape"));
        }
        let mut weights = self
            .starting
            .iter()
            .map(|weight| only_multiply(weight, denominator))
            .collect::<Result<Vec<_>, _>>()?;
        for ((asset, direction), displacement) in self.movements.iter().zip(displacements) {
            let movement = only_multiply(direction, displacement)?;
            weights[*asset] = only_add(&weights[*asset], &movement)?;
        }
        Ok(weights)
    }

    pub(super) fn publish(
        &self,
        selected: &[Selected<'_>],
        budget: &Budget,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<(Allocation, Vec<OnlyDecimal>), PortfolioError> {
        if numerators.len() != self.starting.len() || selected.len() != numerators.len() {
            return Err(numeric("exposure weights do not match the selected axis"));
        }
        validate_weights(numerators, denominator, budget)?;
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let unit_denominator = only_multiply(denominator, &budget.quantum)?;
        let target_units = exact_integer_divide(&budget.invested_weight, &budget.quantum)?;
        let group_numerators = self
            .groups
            .iter()
            .map(|group| sum(group.members.iter().map(|&asset| &numerators[asset]), &zero))
            .collect::<Result<Vec<_>, _>>()?;
        // 两层都读取原分子，组单位只决定组内需要补足的总单位数。
        let group_units = round_units(group_numerators.iter(), &unit_denominator, &target_units)?;
        let mut published = vec![zero; numerators.len()];
        for (group, target) in self.groups.iter().zip(&group_units) {
            let units = round_units(
                group.members.iter().map(|&asset| &numerators[asset]),
                &unit_denominator,
                target,
            )?;
            for (&asset, units) in group.members.iter().zip(&units) {
                published[asset] = only_multiply(units, &budget.quantum)?;
            }
        }
        validate_weights(&published, &one, budget)?;
        let weights = selected
            .iter()
            .zip(&published)
            .filter(|(_, weight)| !weight.is_zero())
            .map(|(candidate, weight)| (candidate.instrument.clone(), weight.clone()))
            .collect();
        Ok((
            Allocation {
                weights,
                cash_weight: budget.cash_weight.clone(),
            },
            published,
        ))
    }
}

fn sum<'a>(
    values: impl Iterator<Item = &'a OnlyDecimal>,
    zero: &OnlyDecimal,
) -> Result<OnlyDecimal, PortfolioError> {
    let total = values
        .into_iter()
        .try_fold(zero.clone(), |total, value| only_add(&total, value))?;
    Ok(total)
}

fn fill(
    remaining: &mut OnlyDecimal,
    lower: &OnlyDecimal,
    upper: &OnlyDecimal,
) -> Result<OnlyDecimal, PortfolioError> {
    let capacity = only_subtract(upper, lower)?;
    let extra = if capacity < *remaining {
        capacity
    } else {
        remaining.clone()
    };
    *remaining = only_subtract(remaining, &extra)?;
    Ok(extra)
}

fn round_units<'a>(
    numerators: impl Iterator<Item = &'a OnlyDecimal>,
    denominator: &OnlyDecimal,
    target: &OnlyDecimal,
) -> Result<Vec<OnlyDecimal>, PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let mut units = Vec::new();
    let mut remainders = Vec::new();
    let mut remaining = target.clone();
    for (index, numerator) in numerators.enumerate() {
        let remainder = only_remainder(numerator, denominator)?;
        let whole = exact_integer_divide(&only_subtract(numerator, &remainder)?, denominator)?;
        remaining = only_subtract(&remaining, &whole)?;
        units.push(whole);
        if !remainder.is_zero() {
            remainders.push((index, remainder));
        }
    }
    if remaining < zero {
        return Err(numeric("exposure rounding target is below the floor units"));
    }
    remainders.sort_unstable_by(|(left_index, left), (right_index, right)| {
        decimal_order(right, left).then_with(|| left_index.cmp(right_index))
    });
    for (index, _) in remainders {
        if remaining.is_zero() {
            break;
        }
        units[index] = only_add(&units[index], &one)?;
        remaining = only_subtract(&remaining, &one)?;
    }
    if !remaining.is_zero() {
        return Err(numeric(
            "exposure rounding cannot allocate the target units",
        ));
    }
    Ok(units)
}

#[cfg(test)]
#[path = "tests/exposure_weights.rs"]
mod tests;
