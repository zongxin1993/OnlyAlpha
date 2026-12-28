//! 回测的分段来自父进程的独立复算。长度和边界均不采信传输对端。
use super::{BACKTEST, Error, RESEARCH, Result, ensure, fields, member_bytes, required};

pub(crate) enum Payload {
    Research(String),
    Backtest {
        parts: Vec<Vec<u8>>,
        tail: [usize; 3],
    },
}

impl Payload {
    pub(super) fn into_bodies(self, research: bool) -> Result<[String; 4]> {
        match self {
            Self::Research(text) if research => {
                let raw = fields(&text, RESEARCH.len())?;
                member_bytes(raw.values().map(|v| v.len()))?;
                let mut bodies = std::array::from_fn(|_| String::new());
                for (key, body) in RESEARCH.into_iter().zip(&mut bodies) {
                    *body = required(&raw, &key.to_ascii_uppercase())?.to_owned();
                }
                Ok(bodies)
            }
            Self::Backtest { parts, tail } if !research => split(parts, tail),
            _ => Err(Error::Mismatch),
        }
    }
}

// 完成证明按固定键序编码。后三件由原类型直接计量，第一件使用剩余长度。
// 逐项核对整个封套，嵌套对象及其经济语义仍由正式 inspect 完整验证。
fn split(parts: Vec<Vec<u8>>, tail: [usize; 3]) -> Result<[String; 4]> {
    const END: &str = r#","schema_version":1}"#;
    let prefixes = BACKTEST.map(|key| {
        let separator = if key == BACKTEST[0] { '{' } else { ',' };
        format!("{separator}\"{key}\":")
    });
    let total = parts.iter().try_fold(0usize, |n, p| {
        n.checked_add(p.len()).ok_or(Error::BudgetExceeded)
    })?;
    let framing = prefixes.iter().map(String::len).sum::<usize>() + END.len();
    let tail_bytes = member_bytes(tail)?;
    let first = total
        .checked_sub(framing)
        .and_then(|n| n.checked_sub(tail_bytes))
        .ok_or(Error::Integrity)?;
    let sizes = [first, tail[0], tail[1], tail[2]];
    member_bytes(sizes)?;
    ensure(!sizes.contains(&0))?;

    let mut parts = parts.into_iter().peekable();
    let mut offset = 0;
    let mut take = |len: usize| -> Result<String> {
        let mut value = Vec::new();
        value
            .try_reserve_exact(len)
            .map_err(|_| Error::BudgetExceeded)?;
        while value.len() < len {
            let part = parts.peek().ok_or(Error::MissingEvidence)?;
            let n = (part.len() - offset).min(len - value.len());
            value.extend_from_slice(&part[offset..offset + n]);
            offset += n;
            if offset == part.len() {
                parts.next();
                offset = 0;
            }
        }
        String::from_utf8(value).map_err(|_| Error::Integrity)
    };
    let mut bodies = std::array::from_fn(|_| String::new());
    for ((prefix, size), body) in prefixes.iter().zip(sizes).zip(&mut bodies) {
        ensure(take(prefix.len())? == *prefix)?;
        *body = take(size)?;
    }
    ensure(take(END.len())? == END)?;
    Ok(bodies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_json::{compact_text, json};

    #[test]
    fn segmented_inventory_above_the_old_aggregate_limit() {
        let size = 32 << 20;
        check_inventory([size, size + 1, size, size]);
    }

    #[test]
    fn segmented_single_result_above_128_mib_reaches_the_publication_manifest() {
        check_inventory([3, 4, (128 << 20) + 1, 3]);
    }

    fn check_inventory(sizes: [usize; 4]) {
        use crate::publication::{Member, member_links};
        use crate::storage::publication::inventory;
        // 只构造分块，不预先分配完整报文。
        let mut parts = Vec::new();
        for (index, key) in BACKTEST.into_iter().enumerate() {
            let separator = if index == 0 { '{' } else { ',' };
            parts.push(format!("{separator}\"{key}\":\"").into_bytes());
            let mut remaining = sizes[index] - 2;
            while remaining > 0 {
                let n = remaining.min(1 << 20);
                parts.push(vec![b'a'; n]);
                remaining -= n;
            }
            parts.push(vec![b'"']);
        }
        parts.push(br#","schema_version":1}"#.to_vec());
        let bodies = Payload::Backtest {
            parts,
            tail: [sizes[1], sizes[2], sizes[3]],
        }
        .into_bodies(false)
        .unwrap();
        let members: Vec<_> = BACKTEST
            .into_iter()
            .zip(bodies)
            .map(|(key, content)| Member {
                descriptor: compact_text(&json!({"key": key, "kind":key.to_ascii_uppercase()})),
                key: key.to_owned(),
                content,
            })
            .collect();
        assert_eq!(
            member_bytes(members.iter().map(|m| m.content.len())),
            Ok(sizes.iter().sum())
        );
        let links = member_links(&members);
        assert_ne!(links["close_curve"], links["execution_facts"]);
        assert_eq!(
            members.iter().map(|m| m.content.len()).collect::<Vec<_>>(),
            sizes
        );
        assert_eq!(
            links["economic_result"] == links["execution_facts"],
            sizes[2] == sizes[3]
        );
        assert!(inventory(&"a".repeat(64), &members).is_ok());
    }

    #[test]
    fn boundaries_preserve_nested_keys_escapes_and_split_utf8() {
        let record = json!({
            "causal_evidence":{"close_curve":[1],"note":"成交, \"close_curve\": 中文"},
            "close_curve":[{"value":"1.000"}],
            "economic_result":{"currency":"USDT"},
            "execution_facts":[{"text":"\\\"}"}],
            "schema_version":1
        });
        let raw = compact_text(&record);
        let expected = BACKTEST.map(|name| compact_text(&record[name]));
        let tail = [expected[1].len(), expected[2].len(), expected[3].len()];
        for width in [1, 2, 5, 37, raw.len()] {
            let parts = raw.as_bytes().chunks(width).map(<[u8]>::to_vec).collect();
            assert_eq!(split(parts, tail).unwrap(), expected);
        }
        for changed in [
            raw.replace("schema_version\":1", "schema_version\":2"),
            raw.replace("economic_result", "economic_resuLt"),
            raw[..raw.len() - 1].to_owned(),
            format!("{raw} "),
        ] {
            assert!(split(vec![changed.into_bytes()], tail).is_err());
        }
        assert!(split(vec![raw.as_bytes().to_vec()], [0, 1, 1]).is_err());
        assert!(split(vec![raw.as_bytes().to_vec()], [1, 2, usize::MAX]).is_err());
        assert!(split(vec![raw.into_bytes()], [1, 2, 3]).is_err());
    }
}
