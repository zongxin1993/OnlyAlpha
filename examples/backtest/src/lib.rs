//! 供有限组合回测宿主使用的 Rust 作者示例入口。

use onlyalpha_strategy::callback::NativePortfolioEntry;

#[path = "../../strategy/weekly_momentum_top10.rs"]
mod weekly_momentum_top10;

/// 与组合原生登记表配合使用的每周动量前十等权作者入口。
pub const WEEKLY_MOMENTUM_TOP10: NativePortfolioEntry =
    NativePortfolioEntry::of::<weekly_momentum_top10::WeeklyMomentumTop10>();
