//! 首次认领占用槽 0 的位置。直接核对控制端使用的私有构造路径。
#[path = "../../../src/worker/schedule.rs"]
mod schedule;

use schedule::{Control, Operation, Schedule, ScheduleError};
use std::time::{Duration, Instant};

include!("../../issue/test_storage_claim_schedule.rs");
