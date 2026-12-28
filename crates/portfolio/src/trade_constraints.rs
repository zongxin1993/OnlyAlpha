//! 单次调仓的比例费用预算、双向成交限额及金额换手约束。

use super::capped_allocation::{StartingWeights, publish, validate_weights};
use super::turnover::{current_snapshot, minimum, round_group_by, turnover_limit};
use super::{
    Allocation, Budget, PortfolioError, Selected, TradeConstraints, TradeCostRate,
    TradeLiquidityLimit, canonical, canonical_risk, decimal_order, numeric,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};
use std::collections::BTreeMap;

pub(super) struct TradeLimits {
    selected: Vec<AssetTrade>,
    exits: Vec<AssetTrade>,
    max_cost: Option<OnlyDecimal>,
    max_turnover: Option<OnlyDecimal>,
}

struct AssetTrade {
    current: OnlyDecimal,
    cost: Option<TradeCostRate>,
    liquidity: Option<TradeLiquidityLimit>,
}

struct TradeTotals {
    cost: OnlyDecimal,
    turnover: OnlyDecimal,
    exceeds_liquidity: bool,
}

struct Tranche {
    asset: usize,
    capacity: OnlyDecimal,
    marginal_cost: OnlyDecimal,
}

pub(super) enum PreparedTrade {
    Fixed(Vec<OnlyDecimal>),
    Variable(Box<TradeWeights>),
}

pub(super) struct TradeWeights {
    pub(super) starting: StartingWeights,
    pub(super) assets: Vec<usize>,
    floor: Vec<OnlyDecimal>,
    retained_count: usize,
    marginal_costs: Vec<OnlyDecimal>,
    cost_slack: Option<OnlyDecimal>,
    turnover_slack: Option<OnlyDecimal>,
}

impl TradeLimits {
    pub(super) fn new(
        selected: &[Selected<'_>],
        input: &TradeConstraints<'_>,
    ) -> Result<Self, PortfolioError> {
        if input.transaction_cost.is_none() && input.liquidity.is_none() {
            return Err(PortfolioError::InvalidInput(
                "trade optimization requires a cost budget or liquidity limits",
            ));
        }

        let mut holdings = current_snapshot(input.current_weights, input.current_cash_weight)?;
        let zero: OnlyDecimal = "0".parse()?;
        for asset in selected {
            holdings
                .entry(asset.key.clone())
                .or_insert_with(|| zero.clone());
        }
        let max_turnover = input.max_gross_turnover.map(turnover_limit).transpose()?;
        let max_cost = input
            .transaction_cost
            .map(|cost| nonnegative_risk(cost.max_cost, "transaction cost budget"))
            .transpose()?;
        let mut rates = input
            .transaction_cost
            .map(|cost| {
                keyed_rows(cost.rates, &holdings, |rate| {
                    Ok(TradeCostRate {
                        buy_rate: nonnegative_risk(&rate.buy_rate, "buy cost rate")?,
                        sell_rate: nonnegative_risk(&rate.sell_rate, "sell cost rate")?,
                    })
                })
            })
            .transpose()?
            .unwrap_or_default();
        let mut liquidity = input
            .liquidity
            .map(|limits| {
                keyed_rows(limits, &holdings, |limit| {
                    Ok(TradeLiquidityLimit {
                        buy_limit: liquidity_limit(&limit.buy_limit)?,
                        sell_limit: liquidity_limit(&limit.sell_limit)?,
                    })
                })
            })
            .transpose()?
            .unwrap_or_default();
        let mut asset_trades = holdings
            .into_iter()
            .map(|(key, current)| {
                let trade = AssetTrade {
                    current,
                    cost: rates.remove(&key),
                    liquidity: liquidity.remove(&key),
                };
                (key, trade)
            })
            .collect::<BTreeMap<_, _>>();
        let selected = selected
            .iter()
            .map(|asset| {
                asset_trades
                    .remove(&asset.key)
                    .ok_or_else(|| numeric("trade inputs lost a selected asset"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            selected,
            exits: asset_trades.into_values().collect(),
            max_cost,
            max_turnover,
        })
    }

    pub(super) fn prepare(&self, budget: &Budget) -> Result<PreparedTrade, PortfolioError> {
        if self.exits.iter().any(|asset| {
            asset
                .liquidity
                .as_ref()
                .is_some_and(|limit| asset.current > limit.sell_limit)
        }) {
            return Err(PortfolioError::Infeasible(
                "an excluded holding cannot be sold within its limit",
            ));
        }
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let mut floor = Vec::with_capacity(self.selected.len());
        let mut retained = Vec::with_capacity(self.selected.len());
        let mut added = Vec::with_capacity(self.selected.len());
        let mut remaining = budget.invested_weight.clone();
        for (asset, trade) in self.selected.iter().enumerate() {
            let (lower, upper) = match &trade.liquidity {
                Some(limit) => {
                    let lower = if trade.current > limit.sell_limit {
                        only_subtract(&trade.current, &limit.sell_limit)?
                    } else {
                        zero.clone()
                    };
                    let upper = only_add(&trade.current, &limit.buy_limit)?;
                    (lower, minimum(&upper, &budget.max_weight).clone())
                }
                None => (zero.clone(), budget.max_weight.clone()),
            };
            if lower > upper {
                return Err(PortfolioError::Infeasible(
                    "liquidity bounds conflict with the asset cap",
                ));
            }
            let split = minimum(&trade.current, &upper);
            if split > &lower {
                let sell_cost = trade.cost.as_ref().map_or(&zero, |cost| &cost.sell_rate);
                retained.push(Tranche {
                    asset,
                    capacity: only_subtract(split, &lower)?,
                    marginal_cost: only_subtract(&zero, sell_cost)?,
                });
            }
            if &upper > split {
                added.push(Tranche {
                    asset,
                    capacity: only_subtract(&upper, split)?,
                    marginal_cost: trade
                        .cost
                        .as_ref()
                        .map_or_else(|| zero.clone(), |cost| cost.buy_rate.clone()),
                });
            }
            remaining = only_subtract(&remaining, &lower)?;
            floor.push(lower);
        }
        if remaining < zero {
            return Err(PortfolioError::Infeasible(
                "liquidity floors exceed the investment budget",
            ));
        }
        if remaining.is_zero() {
            self.check_feasible_start(&floor, &one, budget)?;
            return Ok(PreparedTrade::Fixed(floor));
        }

        // 最大限度保留旧仓使换手最小。两组内按边际费用填充可同时使费用最小。
        let order = |left: &Tranche, right: &Tranche| {
            decimal_order(&left.marginal_cost, &right.marginal_cost)
                .then_with(|| left.asset.cmp(&right.asset))
        };
        retained.sort_unstable_by(order);
        added.sort_unstable_by(order);
        let retained_count = retained.len();
        retained.extend(added);
        let residual_budget = Budget {
            invested_weight: remaining,
            max_weight: budget.max_weight.clone(),
            cash_weight: budget.cash_weight.clone(),
            quantum: budget.quantum.clone(),
        };
        let starting = StartingWeights::with_caps(
            retained
                .iter()
                .map(|tranche| tranche.capacity.clone())
                .collect(),
            &residual_budget,
        )?;
        let mut weights = TradeWeights {
            starting,
            assets: retained.iter().map(|tranche| tranche.asset).collect(),
            floor,
            retained_count,
            marginal_costs: retained
                .into_iter()
                .map(|tranche| tranche.marginal_cost)
                .collect(),
            cost_slack: None,
            turnover_slack: None,
        };
        let origin = weights.aggregate(&weights.starting.weights, &one)?;
        let totals = self.check_feasible_start(&origin, &one, budget)?;
        if weights.starting.weights == weights.starting.caps {
            return Ok(PreparedTrade::Fixed(origin));
        }
        weights.cost_slack = self
            .max_cost
            .as_ref()
            .map(|limit| only_subtract(limit, &totals.cost))
            .transpose()?;
        weights.turnover_slack = self
            .max_turnover
            .as_ref()
            .map(|limit| only_subtract(limit, &totals.turnover))
            .transpose()?;
        Ok(PreparedTrade::Variable(Box::new(weights)))
    }

    pub(super) fn allows_single_unit(
        &self,
        asset: usize,
        budget: &Budget,
    ) -> Result<bool, PortfolioError> {
        if budget.invested_weight > budget.max_weight {
            return Ok(false);
        }
        let mut weights = vec!["0".parse()?; self.selected.len()];
        *weights
            .get_mut(asset)
            .ok_or_else(|| numeric("single-unit trade asset is outside the selected axis"))? =
            budget.invested_weight.clone();
        let one = "1".parse()?;
        let totals = self.totals(&weights, &one)?;
        Ok(self.violation(&totals, &one)?.is_none())
    }

    pub(super) fn verify(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<(), PortfolioError> {
        validate_weights(weights, denominator, budget)?;
        let totals = self.totals(weights, denominator)?;
        if let Some(reason) = self.violation(&totals, denominator)? {
            return Err(numeric(reason));
        }
        Ok(())
    }

    fn check_feasible_start(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<TradeTotals, PortfolioError> {
        validate_weights(weights, denominator, budget)?;
        let totals = self.totals(weights, denominator)?;
        if totals.exceeds_liquidity {
            return Err(numeric(
                "trade starting weights violate their liquidity bands",
            ));
        }
        if let Some(reason) = self.violation(&totals, denominator)? {
            return Err(PortfolioError::Infeasible(reason));
        }
        Ok(totals)
    }

    fn violation(
        &self,
        totals: &TradeTotals,
        denominator: &OnlyDecimal,
    ) -> Result<Option<&'static str>, PortfolioError> {
        if totals.exceeds_liquidity {
            return Ok(Some(
                "planned trade exceeds its directional liquidity limit",
            ));
        }
        if let Some(limit) = &self.max_cost
            && totals.cost > only_multiply(limit, denominator)?
        {
            return Ok(Some("transaction cost exceeds its budget"));
        }
        if let Some(limit) = &self.max_turnover
            && totals.turnover > only_multiply(limit, denominator)?
        {
            return Ok(Some("gross turnover exceeds its limit"));
        }
        Ok(None)
    }

    fn totals(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<TradeTotals, PortfolioError> {
        if weights.len() != self.selected.len() {
            return Err(numeric("trade weights do not match the selected axis"));
        }
        let zero: OnlyDecimal = "0".parse()?;
        let mut totals = TradeTotals {
            cost: zero.clone(),
            turnover: zero.clone(),
            exceeds_liquidity: false,
        };
        // 按原标的计算方向交易量。未入选旧仓按零目标计入清仓。
        for (asset, weight) in self
            .selected
            .iter()
            .zip(weights)
            .chain(self.exits.iter().map(|asset| (asset, &zero)))
        {
            let held = only_multiply(&asset.current, denominator)?;
            let buying = weight >= &held;
            let amount = if buying {
                only_subtract(weight, &held)?
            } else {
                only_subtract(&held, weight)?
            };
            totals.turnover = only_add(&totals.turnover, &amount)?;
            if let Some(cost) = &asset.cost {
                let rate = if buying {
                    &cost.buy_rate
                } else {
                    &cost.sell_rate
                };
                totals.cost = only_add(&totals.cost, &only_multiply(rate, &amount)?)?;
            }
            if let Some(liquidity) = &asset.liquidity {
                let limit = if buying {
                    &liquidity.buy_limit
                } else {
                    &liquidity.sell_limit
                };
                totals.exceeds_liquidity |= amount > only_multiply(limit, denominator)?;
            }
        }
        Ok(totals)
    }
}

impl TradeWeights {
    pub(super) fn constraints(
        &self,
        width: usize,
    ) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
        let (mut rows, mut bounds) = self.starting.constraints(width)?;
        if let Some(slack) = &self.cost_slack {
            rows.push(self.relative_row(width, |index| &self.marginal_costs[index])?);
            bounds.push(slack.clone());
        }
        if let Some(slack) = &self.turnover_slack {
            let negative_one = "-1".parse()?;
            let one = "1".parse()?;
            rows.push(self.relative_row(width, |index| {
                if index < self.retained_count {
                    &negative_one
                } else {
                    &one
                }
            })?);
            bounds.push(slack.clone());
        }
        Ok((rows, bounds))
    }

    fn relative_row<'a>(
        &self,
        width: usize,
        marginal: impl Fn(usize) -> &'a OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let mut row = vec!["0".parse()?; width];
        let anchor = marginal(self.starting.anchor);
        for (column, (index, direction)) in self.starting.movements.iter().enumerate() {
            // 锚点吸收方向相反、大小相同的权重变化。
            row[column] = only_multiply(direction, &only_subtract(marginal(*index), anchor)?)?;
        }
        Ok(row)
    }

    pub(super) fn aggregate(
        &self,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        if numerators.len() != self.assets.len() {
            return Err(numeric("trade tranches do not match the allocation axis"));
        }
        let mut weights = self
            .floor
            .iter()
            .map(|weight| only_multiply(weight, denominator))
            .collect::<Result<Vec<_>, _>>()?;
        for (&asset, numerator) in self.assets.iter().zip(numerators) {
            weights[asset] = only_add(&weights[asset], numerator)?;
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
        if denominator <= &zero || numerators.len() != self.assets.len() {
            return Err(numeric("invalid trade tranches or denominator"));
        }
        for (numerator, cap) in numerators.iter().zip(&self.starting.caps) {
            if numerator < &zero || numerator > &only_multiply(cap, denominator)? {
                return Err(numeric("trade tranche is outside its capacity"));
            }
        }
        validate_weights(
            &self.aggregate(numerators, denominator)?,
            denominator,
            budget,
        )?;
        let unit_denominator = only_multiply(denominator, &budget.quantum)?;
        let (retained, added) = numerators.split_at(self.retained_count);
        let (retention_costs, addition_costs) = self.marginal_costs.split_at(self.retained_count);
        // 保留量向上、新增量向下。两组均优先向边际费用较低的正余数配额补单位。
        let mut units = round_group_by(retained, &unit_denominator, true, |left, right| {
            decimal_order(&retention_costs[left], &retention_costs[right])
        })?;
        units.extend(round_group_by(
            added,
            &unit_denominator,
            false,
            |left, right| decimal_order(&addition_costs[left], &addition_costs[right]),
        )?);
        for unit in &mut units {
            *unit = only_multiply(unit, &budget.quantum)?;
        }
        let one = "1".parse()?;
        let weights = self.aggregate(&units, &one)?;
        validate_weights(&weights, &one, budget)?;
        let (allocation, published) = publish(selected, budget, &weights)?;
        if published != weights {
            return Err(numeric("publication changed the trade weight grid"));
        }
        Ok((allocation, published))
    }
}

fn keyed_rows<T>(
    rows: &[(OnlyInstrumentId, T)],
    assets: &BTreeMap<String, OnlyDecimal>,
    canonicalize: impl Fn(&T) -> Result<T, PortfolioError>,
) -> Result<BTreeMap<String, T>, PortfolioError> {
    if rows.len() != assets.len() {
        return Err(PortfolioError::InvalidInput(
            "trade rows must cover selected assets and current holdings exactly",
        ));
    }
    let mut keyed = BTreeMap::new();
    for (id, value) in rows {
        let key = id.to_string();
        if !assets.contains_key(&key) || keyed.insert(key, canonicalize(value)?).is_some() {
            return Err(PortfolioError::InvalidInput(
                "unexpected or duplicate trade asset",
            ));
        }
    }
    Ok(keyed)
}

fn nonnegative_risk(
    value: &OnlyDecimal,
    field: &'static str,
) -> Result<OnlyDecimal, PortfolioError> {
    let value = canonical_risk(value, field)?;
    if value < "0".parse()? {
        return Err(PortfolioError::InvalidInput(field));
    }
    Ok(value)
}

fn liquidity_limit(value: &OnlyDecimal) -> Result<OnlyDecimal, PortfolioError> {
    let value = canonical(value, "liquidity limit precision")?;
    if value < "0".parse()? || value > "1".parse()? {
        return Err(PortfolioError::InvalidInput(
            "liquidity limit outside [0, 1]",
        ));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "tests/trade_constraints.rs"]
mod tests;
