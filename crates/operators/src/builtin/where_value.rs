use super::super::Cell;

pub(in crate::algebra) fn evaluate(condition: &Cell, when_true: &Cell, when_false: &Cell) -> Cell {
    let condition = condition.as_ref()?;
    let chosen = if *condition > 0 {
        when_true
    } else {
        when_false
    };
    chosen.clone()
}
