//! 头帧只保留小型元数据。仅收到完整的规范页、原正文摘要和 EOF 后才允许进入计算。
use super::{
    frame::{INPUT, encode, invalid, read_frame, write_frame},
    spot_frames::eof,
};
use crate::worker::minute;
use onlyalpha_domain::execution_history::record_digest;
use onlyalpha_json::{Value, json};
use std::io::{self, Read, Write};

const PATHS: [(&str, usize); 5] = [
    ("/bars", 1),
    ("/minute/references/MARK", 128),
    ("/minute/references/INDEX", 128),
    ("/minute/references/FUNDING", 128),
    ("/minute/dataset/reference_seals", 4),
];

fn counts(input: &Value) -> io::Result<[usize; 5]> {
    let start = input["start_ns"].as_i64().ok_or_else(invalid)?;
    let end = input["end_ns"].as_i64().ok_or_else(invalid)?;
    const MIN: i64 = 60_000_000_000;
    if start < 0 || start >= end || start % MIN != 0 || end % MIN != 0 {
        return Err(invalid());
    }
    let n = usize::try_from((end - start) / MIN).map_err(|_| invalid())?;
    if !(3..=minute::MAX_ROWS).contains(&n) {
        return Err(invalid());
    }
    if input["release"]["market"] == "BINANCE_USDM" {
        if start % (1440 * MIN) != 0 || n % 1440 != 0 {
            return Err(invalid());
        }
        Ok([
            n.div_ceil(minute::pages::WIDTH),
            n,
            n,
            n / 480,
            if n > 1440 { n / 1440 } else { 0 },
        ])
    } else {
        Ok([n.div_ceil(minute::pages::WIDTH), 0, 0, 0, 0])
    }
}

pub(super) fn metadata(input: &mut Value) -> io::Result<Value> {
    let sizes = counts(input)?;
    let digest = record_digest(input);
    let len = onlyalpha_json::compact_len(input);
    let mut moved = Vec::new();
    for ((path, _), size) in PATHS.into_iter().zip(sizes) {
        if size == 0 {
            continue;
        }
        let rows = input.pointer_mut(path).ok_or_else(invalid)?;
        if rows.as_array().map(Vec::len) != Some(size) {
            return Err(invalid());
        }
        moved.push((path, rows.take()));
    }
    let result = json!({"minutes":input,"sha256":digest,"bytes":len});
    for (path, data) in moved {
        *input.pointer_mut(path).ok_or_else(invalid)? = data;
    }
    Ok(result)
}

pub(super) fn send(out: &mut impl Write, input: &Value) -> io::Result<()> {
    for ((path, width), size) in PATHS.into_iter().zip(counts(input)?) {
        if size == 0 {
            continue;
        }
        let data = input
            .pointer(path)
            .and_then(Value::as_array)
            .filter(|v| v.len() == size)
            .ok_or_else(invalid)?;
        for (index, page) in data.chunks(width).enumerate() {
            let raw = encode(&json!([path, index, page]), INPUT)?;
            write_frame(out, &raw)?;
        }
    }
    Ok(())
}

pub(super) fn receive(input: &mut impl Read, mut metadata: Value) -> io::Result<Value> {
    if metadata.as_object().map(|m| m.len()) != Some(3) {
        return Err(invalid());
    }
    let mut record = metadata["minutes"].take();
    if !minute::selected(&record) {
        return Err(invalid());
    }
    let len = metadata["bytes"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(invalid)?;
    let mut remaining = len;
    for ((path, width), size) in PATHS.into_iter().zip(counts(&record)?) {
        if size == 0 {
            continue;
        }
        let target = record
            .pointer_mut(path)
            .filter(|v| v.is_null())
            .ok_or_else(invalid)?;
        let mut rows = Vec::new();
        for index in 0..size.div_ceil(width) {
            let mut frame = read_frame(input, INPUT, false)?;
            if frame.as_array().map(Vec::len) != Some(3) || frame[0] != path || frame[1] != index {
                return Err(invalid());
            }
            let Value::Array(page) = frame[2].take() else {
                return Err(invalid());
            };
            if page.len() != (size - rows.len()).min(width) {
                return Err(invalid());
            }
            for row in &page {
                remaining = remaining
                    .checked_sub(onlyalpha_json::compact_len(row))
                    .ok_or_else(invalid)?;
            }
            rows.try_reserve(page.len())
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
            rows.extend(page);
        }
        *target = Value::Array(rows);
    }
    eof(input)?;
    if onlyalpha_json::compact_len(&record) != len || record_digest(&record) != metadata["sha256"] {
        return Err(invalid());
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    // 仅测分页协议。受控时钟的每个槽位使用唯一序号，不冒充历史 K 线或经济复演。
    #[test]
    fn two_year_minute_slots_keep_every_boundary() {
        const N: usize = 731 * 1440;
        let mut original = json!({"release":{"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,"market":"BINANCE_SPOT"},
          "start_ns":0,"end_ns":N as i64*60_000_000_000});
        let mut pages = minute::pages::Builder::default();
        for i in 0..N {
            pages.push(i.into());
        }
        original["bars"] = pages.finish();
        let head = metadata(&mut original).unwrap();
        let mut wire = Vec::new();
        send(&mut wire, &original).unwrap();
        drop(original);
        let restored = receive(&mut wire.as_slice(), head).unwrap();
        let slots = restored["bars"].as_array().unwrap();
        assert_eq!(slots.len(), N.div_ceil(minute::pages::WIDTH));
        assert!(
            minute::pages::rows(slots, N, None)
                .unwrap()
                .enumerate()
                .all(|(i, v)| v.unwrap() == i)
        );
        let usdm = json!({"release":{"market":"BINANCE_USDM"},"start_ns":0,"end_ns":N as i64*60_000_000_000});
        assert_eq!(
            counts(&usdm).unwrap(),
            [N.div_ceil(minute::pages::WIDTH), N, N, 731 * 3, 731]
        );
    }

    #[test]
    fn five_day_usdm_pages_bind_references_across_the_fourth_midnight() {
        use crate::admission::AdmissionError;
        use crate::market_source::references::{check_commitments, simulated_daily_references};

        // 受控 UTC 时钟。成交柱用从 1 开始的槽号，参考行只模拟身份及逐日封存。
        let (source, seals, references) = simulated_daily_references(5);
        let mut bars = minute::pages::Builder::default();
        for slot in 1..=7200 {
            bars.push(slot.into());
        }
        let mut input = json!({
            "release":{"market":"BINANCE_USDM","profile":crate::runtime_generation::MINUTE_USDM_PROFILE},
            "start_ns":0,"end_ns":7200_i64*60_000_000_000,"bars":bars.finish(),
            "minute":{"references":references,"dataset":{"selection":source,"reference_seals":seals}}
        });
        let check = |input: &Value| {
            let dataset = &input["minute"]["dataset"];
            check_commitments(
                &dataset["selection"],
                &dataset["reference_seals"],
                Some(&input["minute"]["references"]),
            )
        };
        let head = metadata(&mut input).unwrap();
        let mut wire = Vec::new();
        send(&mut wire, &input).unwrap();

        // 直接读传输帧，防止收发两端同时改变封存帧宽而往返仍成功。
        const SEALS: &str = "/minute/dataset/reference_seals";
        let mut tail = wire.as_slice();
        loop {
            let frame = read_frame(&mut tail, INPUT, false).unwrap();
            if frame[0] == SEALS {
                assert_eq!(frame, json!([SEALS, 0, &seals.as_array().unwrap()[..4]]));
                break;
            }
        }
        let split = wire.len() - tail.len();
        assert_eq!(
            read_frame(&mut tail, INPUT, true).unwrap(),
            json!([SEALS, 1, [seals[4]]])
        );
        assert_eq!(
            receive(&mut &wire[..split], head.clone())
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut restored = receive(&mut wire.as_slice(), head.clone()).unwrap();
        assert_eq!(restored, input);
        check(&restored).unwrap();
        let pages = restored["bars"].as_array().unwrap();
        assert_eq!(pages[44]["count"], 128);
        assert_eq!(pages[45]["first"], 5760);
        let slots = minute::pages::rows(pages, 7200, None).unwrap();
        assert!(slots.map(|row| row.unwrap()).eq(1..=7200));

        // 数量不变，分别混入上一日末行、同槽异角色及上一日资金费。
        for (role, index, other, from) in [
            ("MARK", 5760, "MARK", 5759),
            ("INDEX", 5760, "MARK", 5760),
            ("FUNDING", 12, "FUNDING", 11),
        ] {
            restored["minute"]["references"][role][index] = references[other][from].clone();
            assert_eq!(check(&restored), Err(AdmissionError::Corrupt), "{role}");
            restored["minute"]["references"][role][index] = references[role][index].clone();
        }

        // 用第四日封存替换第五日。原头帧应拒绝传输，重算传输摘要也不能改变逐日绑定。
        restored["minute"]["dataset"]["reference_seals"][4] = seals[3].clone();
        let changed = metadata(&mut restored).unwrap();
        assert_eq!(head["bytes"], changed["bytes"]);
        wire.truncate(split);
        let frame = encode(&json!([SEALS, 1, [seals[3]]]), INPUT).unwrap();
        write_frame(&mut wire, &frame).unwrap();
        assert_eq!(
            receive(&mut wire.as_slice(), head).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let received = receive(&mut wire.as_slice(), changed).unwrap();
        assert_eq!(check(&received), Err(AdmissionError::Corrupt));
    }

    #[test]
    fn input_pages_exceed_document_without_accepting_reordering_or_partial_data() {
        let mut original = json!({"release":{"profile":crate::runtime_generation::MINUTE_SPOT_PROFILE,"market":"BINANCE_SPOT"},
          "start_ns":0,"end_ns":2305_i64*60_000_000_000});
        let mut pages = minute::pages::Builder::default();
        // 每行使用不同的确定性内容，压缩后的传输量也必须跨过单文档边界。
        for i in 0..2305_u64 {
            let row = (0..96)
                .map(|j| onlyalpha_wasm_host::sha256_hex(&(i * 96 + j).to_be_bytes()))
                .collect::<String>();
            pages.push(Value::String(row));
        }
        original["bars"] = pages.finish();
        let hash = record_digest(&original);
        let head = metadata(&mut original).unwrap();
        assert_eq!(record_digest(&original), hash);
        let mut wire = Vec::new();
        send(&mut wire, &original).unwrap();
        assert!(wire.len() > super::super::spot::DOCUMENT);
        assert_eq!(
            receive(&mut wire.as_slice(), head.clone()).unwrap(),
            original
        );
        let first = 4 + u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
        assert!(receive(&mut &wire[first..], head.clone()).is_err());
        assert!(receive(&mut &wire[..first], head.clone()).is_err());
        let saved = wire[100];
        wire[100] ^= 1;
        assert!(receive(&mut wire.as_slice(), head.clone()).is_err());
        wire[100] = saved;
        wire.push(0);
        assert!(receive(&mut wire.as_slice(), head).is_err());
    }
}
