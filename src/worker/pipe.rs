//! 一次握手、一次输入、一次完成。每帧使用大端 u32 长度，末帧后必须 EOF。
use crate::storage::{sha256_hex, uuid4};
use onlyalpha_json::{Value, encode_record, json};
use std::io::{self, Read, Write};

mod frame;
mod research_result;
mod spot;
mod spot_frames;
pub(super) use frame::{INPUT, encode, read_frame};
use frame::{VERSION, invalid, write_frame};
pub(super) use spot::{EconomicDigests, Transfer, TransferError};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use spot::{check_probe_frames, check_probe_rejection};
pub(super) use spot_frames::Members;

pub(super) const NAME: &str = "onlyalpha-research-compute";
pub(super) const VALIDATION_NAME: &str = "onlyalpha-backtest-validation";
const SPOT_NAME: &str = "onlyalpha-backtest-compute";
pub(super) fn is_child_name(name: &std::ffi::OsStr) -> bool {
    name == NAME || name == VALIDATION_NAME || name == SPOT_NAME
}

pub(super) const DESCRIPTOR: usize = 8 * 1024 * 1024;

pub(super) fn request(scope: Value, input: Value) -> io::Result<Vec<u8>> {
    encode(
        &json!({"protocol":VERSION,"scope":scope,"input":input}),
        INPUT,
    )
}

fn verify_request(frame: &Value) -> io::Result<()> {
    crate::admission::exact_fields(frame, &["protocol", "scope", "input"])
        .map_err(|_| invalid())?;
    if frame["protocol"] != VERSION {
        return Err(invalid());
    }
    verify_attempt(&frame["scope"])
}

fn verify_attempt(scope: &Value) -> io::Result<()> {
    crate::admission::exact_fields(
        scope,
        &[
            "run",
            "attempt",
            "number",
            "worker",
            "generation",
            "binding",
        ],
    )
    .map_err(|_| invalid())?;
    if !matches!(scope["number"].as_i64(), Some(1..=3))
        || ["run", "attempt", "worker"]
            .iter()
            .any(|key| !scope[*key].as_str().is_some_and(uuid4))
        || ["generation", "binding"].iter().any(|key| {
            !scope[*key].as_str().is_some_and(|v| {
                v.len() == 64
                    && v.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        })
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn isolate() -> io::Result<Value> {
    linux::verify_parent_and_pipes()?;
    crate::runtime_generation::require_business_view().map_err(|_| invalid())?;
    crate::runtime_generation::describe_native_runtime().map_err(|_| invalid())
}

/// Mac 上的无状态计算不能授予执行权。握手之前核对进程实物，不能只相信父端的配置。
#[cfg(target_os = "macos")]
fn isolate() -> io::Result<Value> {
    use rustix::fs::{Dir, FileType, OFlags, fcntl_getfl, fstat};
    use std::{fs::File, os::fd::AsRawFd, path::Path};

    let input = fstat(io::stdin())?;
    let output = fstat(io::stdout())?;
    let parent = fstat(io::stderr())?;
    if std::env::current_dir()? != Path::new("/")
        || FileType::from_raw_mode(parent.st_mode) != FileType::Fifo
        || input.st_nlink != 0
        || output.st_nlink != 0
        || parent.st_nlink != 0
        || (parent.st_dev, parent.st_ino) == (input.st_dev, input.st_ino)
        || fcntl_getfl(io::stdin())? & OFlags::RWMODE != OFlags::RDONLY
        || fcntl_getfl(io::stdout())? & OFlags::RWMODE != OFlags::WRONLY
        || fcntl_getfl(io::stderr())? & (OFlags::RWMODE | OFlags::NONBLOCK) != OFlags::RDONLY
    {
        return Err(invalid());
    }
    // 不假设描述符连续。只额外允许本次枚举自己持有的目录句柄。
    let directory = Dir::new(File::open("/dev/fd")?)?;
    let mut remaining = vec![0, 1, 2, directory.fd()?.as_raw_fd()];
    for entry in directory {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if matches!(name, b"." | b"..") {
            continue;
        }
        let number = std::str::from_utf8(name)
            .ok()
            .and_then(|text| text.parse::<i32>().ok())
            .ok_or_else(invalid)?;
        let index = remaining
            .iter()
            .position(|fd| *fd == number)
            .ok_or_else(invalid)?;
        remaining.swap_remove(index);
    }
    if !remaining.is_empty() {
        return Err(invalid());
    }
    watch_parent()?;
    Ok(Value::Null)
}

/// 描述符 2 只监听存活，不传递输入或权限。先排除已断开或携带数据的管道，
/// 随后独立阻塞读取。计算和结果写入可能持锁，不能依赖它们处理停止或刷新缓冲。
#[cfg(target_os = "macos")]
fn watch_parent() -> io::Result<()> {
    use rustix::{
        fs::{OFlags, fcntl_getfl, fcntl_setfl},
        io::{Errno, read},
        process::{Signal, getpid, kill_process},
    };
    let parent = io::stderr();
    let flags = fcntl_getfl(&parent)?;
    fcntl_setfl(&parent, flags | OFlags::NONBLOCK)?;
    let pending = read(&parent, &mut [0_u8][..]);
    fcntl_setfl(&parent, flags)?;
    if pending != Err(Errno::AGAIN) {
        return Err(invalid());
    }
    std::thread::Builder::new()
        .name("compute-parent".into())
        .spawn(move || {
            while read(&parent, &mut [0_u8][..]) == Err(Errno::INTR) {}
            // EOF、写入任何字节或读端损坏都无法证明原父端仍在监督。
            let _ = kill_process(getpid(), Signal::KILL);
            std::process::abort();
        })?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn isolate() -> io::Result<Value> {
    Ok(Value::Null)
}

pub(super) fn child() -> io::Result<()> {
    let inherited = std::env::vars_os().any(|(key, _)| {
        // Darwin can add its text encoding entry even after env_clear().
        !cfg!(target_os = "macos") || key != "__CF_USER_TEXT_ENCODING"
    });
    if inherited || std::env::args_os().count() != 1 {
        return Err(invalid());
    }
    for fd in [
        rustix::fs::fstat(io::stdin())?,
        rustix::fs::fstat(io::stdout())?,
    ] {
        if rustix::fs::FileType::from_raw_mode(fd.st_mode) != rustix::fs::FileType::Fifo {
            return Err(invalid());
        }
    }
    let descriptor = isolate()?;
    let mut out = io::stdout().lock();
    write_frame(&mut out, &encode(&descriptor, DESCRIPTOR)?)?;
    let mut input = io::stdin().lock();
    let name = std::env::args_os().next().ok_or_else(invalid)?;
    let frame = read_frame(
        &mut input,
        if name == NAME {
            INPUT
        } else {
            spot_frames::META
        },
        name == NAME,
    )?;
    if !descriptor.is_null()
        && descriptor["runtime_generation_fingerprint"] != frame["scope"]["generation"]
    {
        return Err(invalid());
    }
    crate::runtime_generation::diagnostic::child(
        &frame["scope"],
        name == NAME,
        name == VALIDATION_NAME,
    )
    .map_err(|_| invalid())?;
    if name != NAME {
        let image = descriptor["loaded_image"]["artifact_sha256"].as_str();
        return spot::child(frame, &mut input, &mut out, image, name == VALIDATION_NAME);
    }
    verify_request(&frame)?;
    let digest = sha256_hex(&encode(&frame, INPUT)?);
    frame::write_research_result(
        &mut out,
        &digest,
        super::research::compute(&frame["input"]).map(|result| result.into_members()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_meter_rejects_empty_or_overflowing_payloads() {
        let request = sha256_hex(b"request");
        for (initial, tail) in [(0, &b""[..]), (usize::MAX - 1, b"ab")] {
            assert_eq!(
                Members::check_meter(&request, initial, tail)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        let header = Members::check_meter(&request, 0, b"abc").unwrap();
        assert_eq!(header["parts"][0]["length"], json!(3));
        assert_eq!(
            header["parts"][0]["sha256"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
