//! 冻结的买卖限价。基点偏移只使用本次决策已经可见的成交收盘价。
use crate::callback::{InstrumentContext, StrategyError, StrategyParameter, StrategyResult};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    numeric::{OnlyDecimal, only_add, only_multiply, only_quantize, only_remainder, only_subtract},
};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy)]
pub struct LimitBasis<'a> {
    pub close: &'a OnlyDecimal,
    pub tick: &'a OnlyDecimal,
    pub rules: Option<&'a onlyalpha_domain::market_rules::OnlyStaticLimitRules>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseOffsets {
    buy: i64,
    sell: i64,
}
impl CloseOffsets {
    pub fn new(buy: i64, sell: i64) -> StrategyResult<Self> {
        if buy <= -10000 || sell <= -10000 {
            return Err(StrategyError::InvalidDefinition(
                "nonpositive limit multiplier",
            ));
        }
        Ok(Self { buy, sell })
    }
    pub fn basis_points(&self) -> [i64; 2] {
        [self.buy, self.sell]
    }
    pub fn from_params(
        params: &BTreeMap<String, StrategyParameter>,
    ) -> StrategyResult<Option<Self>> {
        use StrategyParameter::{Decimal, Integer};
        match (
            params.get("buy_limit"),
            params.get("sell_limit"),
            params.get("buy_offset_bps"),
            params.get("sell_offset_bps"),
        ) {
            (Some(Decimal(buy)), Some(Decimal(sell)), None, None)
                if !buy.is_negative()
                    && !buy.is_zero()
                    && !sell.is_negative()
                    && !sell.is_zero() =>
            {
                Ok(None)
            }
            (None, None, Some(Integer(buy)), Some(Integer(sell))) => {
                Self::new(*buy, *sell).map(Some)
            }
            _ => Err(StrategyError::InvalidDefinition(
                "one complete limit pair required",
            )),
        }
    }
    /// 买价向下、卖价向上取整到最小变动单位，不能用小数位舍入代替价格网格。
    pub fn price(self, side: OnlyOrderSide, basis: LimitBasis<'_>) -> StrategyResult<OnlyDecimal> {
        let LimitBasis { close, tick, .. } = basis;
        if close.is_zero() || close.is_negative() || tick.is_zero() || tick.is_negative() {
            return Err(StrategyError::InvalidInput("invalid limit basis"));
        }
        let bps = match side {
            OnlyOrderSide::Buy => self.buy,
            OnlyOrderSide::Sell => self.sell,
        };
        let scale = only_multiply(
            &(i128::from(bps) + 10000).to_string().parse()?,
            &"0.0001".parse()?,
        )?;
        let raw = only_multiply(close, &scale)?;
        let remainder = only_remainder(&raw, tick)?;
        let floor = only_subtract(&raw, &remainder)?;
        let price = if side == OnlyOrderSide::Sell && !remainder.is_zero() {
            only_add(&floor, tick)?
        } else {
            floor
        };
        if price.is_zero() {
            return Err(StrategyError::InvalidInput("limit below price grid"));
        }
        Ok(only_quantize(&price, tick)?)
    }
}

impl InstrumentContext<'_> {
    pub fn limit_price(&self, side: OnlyOrderSide) -> StrategyResult<OnlyDecimal> {
        if let Some(offsets) = CloseOffsets::from_params(self.params)? {
            return offsets.price(
                side,
                self.limit_basis
                    .ok_or(StrategyError::InvalidInput("missing closed bar"))?,
            );
        }
        let name = if side == OnlyOrderSide::Buy {
            "buy_limit"
        } else {
            "sell_limit"
        };
        match self.params.get(name) {
            Some(StrategyParameter::Decimal(value)) => Ok(value.clone()),
            _ => Err(StrategyError::InvalidInput("missing limit")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_offsets_use_signed_basis_points_and_directional_ticks() {
        let close = "101.25".parse().unwrap();
        let tick = "0.05".parse().unwrap();
        let basis = LimitBasis {
            close: &close,
            tick: &tick,
            rules: None,
        };
        for (b, s, expected) in [
            (10, -10, ["101.35", "101.15"]),
            (-10, 10, ["101.10", "101.40"]),
            (0, 0, ["101.25", "101.25"]),
        ] {
            let policy = CloseOffsets::new(b, s).unwrap();
            for (side, price) in [OnlyOrderSide::Buy, OnlyOrderSide::Sell]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(policy.price(side, basis).unwrap().to_string(), price);
            }
        }
        assert!(CloseOffsets::new(-10000, 1).is_err());
        assert!(
            CloseOffsets::new(-9999, 1)
                .unwrap()
                .price(OnlyOrderSide::Buy, basis)
                .is_err()
        );
        let mut params = BTreeMap::from([
            ("buy_offset_bps".into(), StrategyParameter::Integer(0)),
            ("sell_offset_bps".into(), StrategyParameter::Integer(1)),
        ]);
        assert!(CloseOffsets::from_params(&params).unwrap().is_some());
        params.insert("buy_limit".into(), StrategyParameter::Decimal(close));
        assert!(CloseOffsets::from_params(&params).is_err());
    }
}
