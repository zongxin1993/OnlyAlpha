//! 一次握手、一次输入、一次完成。每帧使用大端 u32 长度，末帧后必须 EOF。
use crate::storage::{sha256_hex, uuid4};
use onlyalpha_json::{Value, encode_record, json};
use std::io::{self, Read, Write};

mod frame;
mod minute_pages;
mod research_result;
mod spot;
mod spot_frames;
pub(super) use frame::{INPUT, encode, read_frame};
use frame::{VERSION, invalid, write_frame};
pub(super) use spot::{DOCUMENT, EconomicDigests, PARTS, Transfer, TransferError};
// 研究按整窗传输。每根至多四列 64 字节十进制文本、纳秒时间和 JSON 分隔符。
// 回测分页仍沿用 INPUT 的 1 MiB 帧。
pub(super) const RESEARCH_INPUT: usize = 10 << 20;
pub(super) const RESEARCH_OUTPUT: usize = frame::OUTPUT;
pub(super) const SPOT_HEADER: usize = spot_frames::META;
pub(super) const SPOT_CHUNK: usize = spot_frames::CHUNK;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use spot::{check_probe_frames, check_probe_rejection};
pub(super) use spot_frames::Members;

#[cfg(test)]
pub(crate) fn minute_payload(proof: Value) -> crate::publication::Payload {
    let mut blocks = spot_frames::Blocks::default();
    let (len, tail) = spot::emit_owned_minute(&mut blocks, proof).unwrap();
    assert_eq!(blocks.len, len);
    blocks.tail = tail;
    Members::Spot(blocks).into_payload().unwrap()
}

impl Members {
    pub(super) fn into_payload(self) -> io::Result<crate::publication::Payload> {
        use crate::publication::Payload;
        match self {
            Self::Single(bytes) => Ok(Payload::Research(
                String::from_utf8(bytes).map_err(|_| invalid())?,
            )),
            Self::Spot(blocks) => {
                let len = blocks.parts.iter().try_fold(0usize, |total, part| {
                    total.checked_add(part.len()).ok_or_else(invalid)
                })?;
                if len != blocks.len {
                    return Err(invalid());
                }
                Ok(Payload::Backtest {
                    parts: blocks.parts,
                    tail: blocks.tail,
                })
            }
        }
    }
}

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
        RESEARCH_INPUT,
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
            RESEARCH_INPUT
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
    let digest = sha256_hex(&encode(&frame, RESEARCH_INPUT)?);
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
    fn research_window_frame_carries_all_prices_without_changing_backtest_chunks() {
        let count = crate::research_dataset::MAX_ROWS;
        let rows = (1..=count as i64)
            .map(|i| {
                json!([
                    1_796_140_560_000_000_000i64 + i * 60_000_000_000,
                    "65000.12000000",
                    "65001.34000000",
                    "64999.99000000",
                    "65000.34000000",
                    "218.42882000"
                ])
            })
            .collect::<Vec<_>>();
        let raw = request(Value::Null, json!({"rows":rows})).unwrap();
        assert!(raw.len() > INPUT);
        assert_eq!(INPUT, 1 << 20);
        let mut frame = vec![];
        write_frame(&mut frame, &raw).unwrap();
        assert!(read_frame(&mut frame.as_slice(), INPUT, true).is_err());
        assert_eq!(
            read_frame(&mut frame.as_slice(), RESEARCH_INPUT, true).unwrap()["input"]["rows"],
            Value::Array(rows)
        );
        let oversized = ((RESEARCH_INPUT + 1) as u32).to_be_bytes();
        assert!(read_frame(&mut oversized.as_slice(), RESEARCH_INPUT, true).is_err());
    }

    #[test]
    fn streamed_completion_matches_the_original_protocol_across_chunk_boundaries() {
        // 固定一条独立的 V2 报文，避免发送和对照路径共用头部或块前缀时一起出错。
        let digest = "0".repeat(64);
        let header = concat!(
            r#"{"end":true,"parts":[{"length":3,"name":"completion","sha256":""#,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            r#""}],"protocol":"ONLYALPHA_SPOT_PIPE_V2","purpose":"BACKTEST_EXECUTION","#,
            r#""request_sha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
        );
        let mut expected = (header.len() as u32).to_be_bytes().to_vec();
        expected.extend_from_slice(header.as_bytes());
        expected.extend_from_slice(&[0, 0, 0, 8, 0, 0, 0, 0, 0]);
        expected.extend_from_slice(b"abc");
        let mut actual = Vec::new();
        spot::stream_completion(&mut actual, &digest, |out| {
            out.write_all(b"abc").unwrap();
            Ok(3)
        })
        .unwrap();
        assert_eq!(actual, expected);

        let request = sha256_hex(b"frozen");
        for len in [
            1,
            SPOT_CHUNK - 1,
            SPOT_CHUNK,
            SPOT_CHUNK + 1,
            2 * SPOT_CHUNK + 3,
        ] {
            let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let mut expected = Vec::new();
            spot_frames::write_success(
                &mut expected,
                &request,
                false,
                &Members::Single(data.clone()),
            )
            .unwrap();
            let mut received = Vec::new();
            spot::stream_completion(&mut received, &request, |out| {
                for fragment in data.chunks(789) {
                    out.write_all(fragment).unwrap();
                }
                Ok(len)
            })
            .unwrap();
            assert!(received == expected, "分块结果不一致，长度 {len}");

            let mut blocks = spot_frames::Blocks::default();
            let mut reserved = 0;
            spot_frames::BlockWriter {
                blocks: &mut blocks,
                reserve: |size| {
                    reserved += size;
                    Ok(())
                },
            }
            .write_all(&data)
            .unwrap();
            let body = Members::Spot(blocks);
            assert_eq!(reserved, len.div_ceil(SPOT_CHUNK) * SPOT_CHUNK);
            assert_eq!(body.len(), len);
            assert!(body.chunks().eq(data.chunks(SPOT_CHUNK)));
        }
    }

    #[test]
    fn owned_minute_members_match_independent_wire_and_publication_sizes() {
        let proof = json!({"schema_version":1,"causal_evidence":{"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","note":"分段".repeat(SPOT_CHUNK)},
            "close_curve":{"rows":[{"timestamp_ns":129}]},"economic_result":{"price":"61050.00"},"execution_facts":{"inputs":[]}});
        let expected = onlyalpha_json::compact_bytes(&proof);
        let sizes = ["close_curve", "economic_result", "execution_facts"]
            .map(|key| onlyalpha_json::compact_len(&proof[key]));
        let mut out = Vec::new();
        let (len, tail) = spot::emit_owned_minute(&mut out, proof.clone()).unwrap();
        assert_eq!(out, expected);
        assert_eq!(len, expected.len());
        assert_eq!(tail, sizes);
        let mut limited = spot_frames::Blocks::default();
        let mut remaining = SPOT_CHUNK;
        let mut writer = spot_frames::BlockWriter {
            blocks: &mut limited,
            reserve: |n| {
                remaining = remaining.checked_sub(n).ok_or(io::ErrorKind::OutOfMemory)?;
                Ok(())
            },
        };
        assert!(
            spot::emit_owned_minute(&mut writer, proof)
                .unwrap_err()
                .rejection()
                .is_none()
        );
        let limited = Members::Spot(limited);
        assert_eq!(limited.len(), SPOT_CHUNK);
        assert_eq!(limited.chunks().next().unwrap(), &expected[..SPOT_CHUNK]);
        assert!(spot::emit_owned_minute(&mut io::sink(), json!({"schema_version":1})).is_err());
    }

    #[test]
    fn minute_encoding_streams_the_same_bytes_and_stops_at_the_reserved_prefix() {
        let proof =
            json!({"economic_result":{"price":"61050.00"},"history":"值".repeat(SPOT_CHUNK)});
        let bytes = encode_record(&proof, onlyalpha_json::compact_len(&proof)).unwrap();
        let digest = sha256_hex(b"minute");
        let mut expected = Vec::new();
        spot_frames::write_success(
            &mut expected,
            &digest,
            false,
            &Members::Single(bytes.clone()),
        )
        .unwrap();
        let mut actual = Vec::new();
        spot::stream_completion(&mut actual, &digest, |out| spot::emit_minute(out, &proof))
            .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            onlyalpha_json::write_record(&proof, io::sink(), bytes.len() - 1),
            Err(onlyalpha_json::JsonError::ResourceLimit)
        );
        let mut blocks = spot_frames::Blocks::default();
        let mut remaining = SPOT_CHUNK;
        let mut writer = spot_frames::BlockWriter {
            blocks: &mut blocks,
            reserve: |n| {
                remaining = remaining.checked_sub(n).ok_or(io::ErrorKind::OutOfMemory)?;
                Ok(())
            },
        };
        let failure = spot::emit_minute(&mut writer, &proof).unwrap_err();
        assert!(failure.rejection().is_none());
        let body = Members::Spot(blocks);
        assert_eq!(body.len(), SPOT_CHUNK);
        assert_eq!(body.chunks().next().unwrap(), &bytes[..SPOT_CHUNK]);
    }

    #[test]
    fn parent_reserves_each_block_before_extending_the_candidate() {
        use spot_frames::{BlockWriter, Blocks};
        let mut blocks = Blocks::default();
        let mut remaining = SPOT_CHUNK;
        let mut writer = BlockWriter {
            blocks: &mut blocks,
            reserve: |n| {
                remaining = remaining.checked_sub(n).ok_or(io::ErrorKind::OutOfMemory)?;
                Ok(())
            },
        };
        writer.write_all(&vec![2; SPOT_CHUNK - 1]).unwrap();
        // 本块只剩一个字节。下一块申请失败时，已写入的前缀仍要与计数一致。
        assert_eq!(
            writer.write_all(&[1, 3]).unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );
        assert_eq!(
            writer.write_all(&[3]).unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );
        let body = Members::Spot(blocks);
        assert_eq!(body.len(), SPOT_CHUNK);
        assert_eq!(body.chunks().count(), 1);
        let chunk = body.chunks().next().unwrap();
        assert_eq!(chunk.len(), body.len());
        assert_eq!(chunk.last(), Some(&1));
        assert_eq!(remaining, 0);
    }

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
