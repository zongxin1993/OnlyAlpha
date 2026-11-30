use super::super::{Cell, Decimal};

pub(in crate::algebra) fn evaluate(condition: &Cell, when_true: &Cell, when_false: &Cell) -> Cell {
    let condition = condition.as_ref()?;
    let chosen = if *condition > Decimal::from(0) {
        when_true
    } else {
        when_false
    };
    chosen.clone()
}
