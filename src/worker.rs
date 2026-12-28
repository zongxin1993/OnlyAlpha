//! 有限作业宿主。数据库拥有执行权，生命周期调度只限制进程内的操作时间。

use crate::admission::RunCommandKind;
use crate::runtime_generation::{self, Error};
use onlyalpha_json::Value;

mod channel;
pub(crate) use channel::Shutdown;
pub(crate) use process::Joined;
pub(crate) use process::{UnconfirmedValidation, minute_time_limit, validate_preparation};
mod control;
mod job_memory;
pub(crate) use job_memory::history_memory;
pub(crate) mod minute;
mod pipe;
#[cfg(test)]
pub(crate) use pipe::minute_payload;
mod process;
pub(crate) mod research;
pub mod schedule;
mod server;
pub(crate) mod spot;
const SLOTS: usize = 2;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use spot::verify_spot_probe;

/// 专用计算进程无控制会话，不能受理、认领或终结任何作业。
pub fn computation_entry() -> Option<std::process::ExitCode> {
    if !pipe::is_child_name(std::env::args_os().next()?.as_os_str()) {
        return None;
    }
    Some(if pipe::child().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}

pub(crate) fn execution_probe(kind: RunCommandKind, image_sha: &str) -> Result<Value, Error> {
    match kind {
        RunCommandKind::Research => research::probe(),
        RunCommandKind::Backtest => spot::probe(image_sha),
    }
}

/// 单批接管，队列耗尽后释放写权。
pub fn run() -> Result<(), String> {
    start(false, false)
}

/// 部署方托管的本机常驻管道宿主。
pub fn serve() -> Result<(), String> {
    start(true, false)
}

/// 仅监听本机回环地址的 HTTP 宿主，与管道入口互斥。
pub fn serve_http() -> Result<(), String> {
    start(true, true)
}

fn start(resident: bool, http: bool) -> Result<(), String> {
    let image = runtime_generation::approved_worker().map_err(|e| e.to_string())?;
    if !runtime_generation::execution_advertised(RunCommandKind::Research, &image)
        .map_err(|e| e.to_string())?
    {
        return Err("当前映像没有可核验的作业执行能力。".into());
    }
    let generation = image["runtime_generation_fingerprint"]
        .as_str()
        .ok_or("缺少 Generation 身份。")?;
    tokio::runtime::Builder::new_current_thread()
        // Linux 的父线程退出会触发子进程的 PDEATHSIG。保留创建线程直至
        // 普通作业的回收窗口结束。长作业由监督者单独持有原创建线程。
        .thread_keep_alive(process::LIMIT + process::REAP_WINDOW)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(control::run(generation.to_owned(), resident, http))
}
