//! 固定投资额下的双边换手约束与分组权重量化。

use super::capped_allocation::{StartingWeights, publish, validate_weights};
use super::exact::exact_integer_divide;
use super::{
    Allocation, Budget, PortfolioError, Selected, TurnoverConstraint, canonical, decimal_order,
    numeric,
};
use onlyalpha_domain::identifiers::OnlyInstrumentId;
use onlyalpha_domain::numeric::{
    OnlyDecimal, only_add, only_multiply, only_remainder, only_subtract,
};
use std::cmp::Ordering;
use std::collections::BTreeMap;

const MAX_CURRENT_HOLDINGS: usize = 256;

pub(super) struct Turnover {
    current: Vec<OnlyDecimal>,
    total_current: OnlyDecimal,
    excluded_current: OnlyDecimal,
    limit: OnlyDecimal,
}

pub(super) struct TurnoverWeights {
    pub(super) starting: StartingWeights,
    pub(super) assets: Vec<usize>,
    asset_count: usize,
    retained_count: usize,
    turnover_slack: OnlyDecimal,
}

impl Turnover {
    pub(super) fn new(
        selected: &[Selected<'_>],
        input: &TurnoverConstraint<'_>,
    ) -> Result<Self, PortfolioError> {
        let limit = turnover_limit(input.max_gross_turnover)?;
        let mut by_id = current_snapshot(input.current_weights, input.current_cash_weight)?;
        let total_current = sum(by_id.values())?;
        let zero: OnlyDecimal = "0".parse()?;
        let current = selected
            .iter()
            .map(|asset| by_id.remove(&asset.key).unwrap_or_else(|| zero.clone()))
            .collect();
        let excluded_current = sum(by_id.values())?;
        Ok(Self {
            current,
            total_current,
            excluded_current,
            limit,
        })
    }

    pub(super) fn prepare(&self, budget: &Budget) -> Result<TurnoverWeights, PortfolioError> {
        let retained_caps: Vec<_> = self
            .current
            .iter()
            .map(|held| minimum(held, &budget.max_weight).clone())
            .collect();
        let asset_count = retained_caps.len();
        let mut assets = Vec::with_capacity(2 * asset_count);
        let mut caps = Vec::with_capacity(2 * asset_count);
        for (asset, cap) in retained_caps.iter().enumerate() {
            if !cap.is_zero() {
                assets.push(asset);
                caps.push(cap.clone());
            }
        }
        let retained_count = caps.len();
        for (asset, retained_cap) in retained_caps.iter().enumerate() {
            let cap = only_subtract(&budget.max_weight, retained_cap)?;
            if !cap.is_zero() {
                assets.push(asset);
                caps.push(cap);
            }
        }

        // 先填保留量，初始解同时达到组合容量和可保留总量的上界。
        let starting = StartingWeights::with_caps(caps, budget)?;
        let retained = sum(starting.weights[..retained_count].iter())?;
        let minimum_turnover = self.gross_at_retained(&budget.invested_weight, &retained)?;
        if minimum_turnover > self.limit {
            return Err(PortfolioError::Infeasible(
                "minimum gross turnover exceeds its limit",
            ));
        }
        let turnover_slack = only_subtract(&self.limit, &minimum_turnover)?;
        Ok(TurnoverWeights {
            starting,
            assets,
            asset_count,
            retained_count,
            turnover_slack,
        })
    }

    pub(super) fn allows_single_unit(
        &self,
        asset: usize,
        budget: &Budget,
    ) -> Result<bool, PortfolioError> {
        if budget.invested_weight > budget.max_weight {
            return Ok(false);
        }
        let held = self
            .current
            .get(asset)
            .ok_or_else(|| numeric("turnover single-unit asset is outside the selected axis"))?;
        let retained = minimum(held, &budget.invested_weight);
        Ok(self.gross_at_retained(&budget.invested_weight, retained)? <= self.limit)
    }

    fn gross_at_retained(
        &self,
        invested: &OnlyDecimal,
        retained: &OnlyDecimal,
    ) -> Result<OnlyDecimal, PortfolioError> {
        Ok(only_subtract(
            &only_add(&self.total_current, invested)?,
            &only_multiply(retained, &"2".parse()?)?,
        )?)
    }

    pub(super) fn verify(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<(), PortfolioError> {
        if weights.len() != self.current.len() {
            return Err(numeric("turnover weights do not match the selected axis"));
        }
        validate_weights(weights, denominator, budget)?;
        // 直接按原标的计算买卖绝对变动，并计入未入选旧仓的清仓。
        let mut gross = only_multiply(&self.excluded_current, denominator)?;
        for (weight, held) in weights.iter().zip(&self.current) {
            let current = only_multiply(held, denominator)?;
            let traded = if weight < &current {
                only_subtract(&current, weight)?
            } else {
                only_subtract(weight, &current)?
            };
            gross = only_add(&gross, &traded)?;
        }
        if gross > only_multiply(&self.limit, denominator)? {
            return Err(numeric("gross turnover exceeds its certified limit"));
        }
        Ok(())
    }
}

pub(super) fn current_snapshot(
    weights: &[(OnlyInstrumentId, OnlyDecimal)],
    cash: &OnlyDecimal,
) -> Result<BTreeMap<String, OnlyDecimal>, PortfolioError> {
    if weights.len() > MAX_CURRENT_HOLDINGS {
        return Err(PortfolioError::InvalidInput(
            "turnover snapshot exceeds 256 current holdings",
        ));
    }
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let cash = canonical(cash, "turnover current cash weight precision")?;
    if cash < zero || cash > one {
        return Err(PortfolioError::InvalidInput(
            "turnover current cash weight outside [0, 1]",
        ));
    }
    let mut by_id = BTreeMap::new();
    let mut total = cash;
    for (instrument, weight) in weights {
        let weight = canonical(weight, "turnover current weight precision")?;
        if weight <= zero || weight > one {
            return Err(PortfolioError::InvalidInput(
                "turnover current weight outside (0, 1]",
            ));
        }
        total = only_add(&total, &weight)?;
        if by_id.insert(instrument.to_string(), weight).is_some() {
            return Err(PortfolioError::InvalidInput(
                "duplicate turnover current instrument",
            ));
        }
    }
    if total != one {
        return Err(PortfolioError::InvalidInput(
            "turnover current weights and cash must sum to one",
        ));
    }
    Ok(by_id)
}

pub(super) fn turnover_limit(value: &OnlyDecimal) -> Result<OnlyDecimal, PortfolioError> {
    let limit = canonical(value, "gross turnover limit precision")?;
    if limit < "0".parse()? || limit > "2".parse()? {
        return Err(PortfolioError::InvalidInput(
            "gross turnover limit outside [0, 2]",
        ));
    }
    Ok(limit)
}

impl TurnoverWeights {
    pub(super) fn constraints(
        &self,
        width: usize,
    ) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
        let (mut coefficients, mut bounds) = self.starting.constraints(width)?;
        let zero: OnlyDecimal = "0".parse()?;
        let two: OnlyDecimal = "2".parse()?;
        let mut turnover_row = vec![zero.clone(); width];
        let anchor_retained = self.starting.anchor < self.retained_count;
        for (column, (index, direction)) in self.starting.movements.iter().enumerate() {
            let retained = *index < self.retained_count;
            // 换手对保留量变化的系数为 −2，锚点吸收相反方向的变化。
            turnover_row[column] = match (anchor_retained, retained) {
                (true, false) => only_multiply(&two, direction)?,
                (false, true) => only_subtract(&zero, &only_multiply(&two, direction)?)?,
                _ => zero.clone(),
            };
        }
        coefficients.push(turnover_row);
        bounds.push(self.turnover_slack.clone());
        Ok((coefficients, bounds))
    }

    pub(super) fn aggregate(
        &self,
        tranches: &[OnlyDecimal],
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        if tranches.len() != self.assets.len() {
            return Err(numeric(
                "turnover tranches do not match the allocation axis",
            ));
        }
        let mut weights = vec!["0".parse()?; self.asset_count];
        for (&asset, weight) in self.assets.iter().zip(tranches) {
            weights[asset] = only_add(&weights[asset], weight)?;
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
        let zero: OnlyDecimal = "0".parse()?;
        if numerators.len() != self.assets.len() || denominator <= &zero {
            return Err(numeric("invalid turnover tranches or denominator"));
        }
        for (numerator, cap) in numerators.iter().zip(&self.starting.caps) {
            if numerator < &zero || numerator > &only_multiply(cap, denominator)? {
                return Err(numeric("turnover tranche is outside its capacity"));
            }
        }
        if sum(numerators.iter())? != only_multiply(&budget.invested_weight, denominator)? {
            return Err(numeric(
                "turnover tranches do not sum to the investment budget",
            ));
        }

        let unit_denominator = only_multiply(denominator, &budget.quantum)?;
        let (retained, added) = numerators.split_at(self.retained_count);
        // 向上量化保留量合计，同时向下量化新增量合计，确保总量与换手均合规。
        let mut units = round_group(retained, &unit_denominator, true)?;
        units.extend(round_group(added, &unit_denominator, false)?);
        for unit in &mut units {
            *unit = only_multiply(unit, &budget.quantum)?;
        }
        let weights = self.aggregate(&units)?;
        // 合计后的权重已经在发布网格上，每项原配额都为整数。
        publish(selected, budget, &weights)
    }
}

fn round_group(
    numerators: &[OnlyDecimal],
    unit_denominator: &OnlyDecimal,
    round_up: bool,
) -> Result<Vec<OnlyDecimal>, PortfolioError> {
    round_group_by(numerators, unit_denominator, round_up, |_, _| {
        Ordering::Equal
    })
}

pub(super) fn round_group_by(
    numerators: &[OnlyDecimal],
    unit_denominator: &OnlyDecimal,
    round_up: bool,
    priority: impl Fn(usize, usize) -> Ordering,
) -> Result<Vec<OnlyDecimal>, PortfolioError> {
    let one: OnlyDecimal = "1".parse()?;
    let total = sum(numerators.iter())?;
    let tail = only_remainder(&total, unit_denominator)?;
    let mut target = exact_integer_divide(&only_subtract(&total, &tail)?, unit_denominator)?;
    if round_up && !tail.is_zero() {
        target = only_add(&target, &one)?;
    }

    let mut units = Vec::with_capacity(numerators.len());
    let mut remainders = Vec::with_capacity(numerators.len());
    for (index, numerator) in numerators.iter().enumerate() {
        let remainder = only_remainder(numerator, unit_denominator)?;
        let floor = exact_integer_divide(&only_subtract(numerator, &remainder)?, unit_denominator)?;
        target = only_subtract(&target, &floor)?;
        units.push(floor);
        if !remainder.is_zero() {
            remainders.push((index, remainder));
        }
    }
    // 同优先级比较精确余数，同余数按组内的规范 ID 顺序。
    remainders.sort_unstable_by(|(left_index, left), (right_index, right)| {
        priority(*left_index, *right_index)
            .then_with(|| decimal_order(right, left))
            .then_with(|| left_index.cmp(right_index))
    });
    for (index, _) in remainders {
        if target.is_zero() {
            break;
        }
        units[index] = only_add(&units[index], &one)?;
        target = only_subtract(&target, &one)?;
    }
    if !target.is_zero() {
        return Err(numeric(
            "turnover rounding could not distribute its group remainder",
        ));
    }
    Ok(units)
}

fn sum<'a>(
    mut values: impl Iterator<Item = &'a OnlyDecimal>,
) -> Result<OnlyDecimal, PortfolioError> {
    Ok(values.try_fold("0".parse()?, |total, value| only_add(&total, value))?)
}

pub(super) fn minimum<'a>(left: &'a OnlyDecimal, right: &'a OnlyDecimal) -> &'a OnlyDecimal {
    if left <= right { left } else { right }
}

#[cfg(test)]
#[path = "tests/turnover.rs"]
mod tests;
