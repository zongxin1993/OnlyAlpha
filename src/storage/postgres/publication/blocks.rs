//! 事务外只生成字节范围及有序目录。分块是存储细节，不改变冻结计划或正文。
use super::{Error, Result, sha256_hex};
use crate::publication::ROW_BYTES;

pub(super) const BLOCK: usize = 4 << 20;
const PREFIX: &str = "OA1:";

pub(super) struct Layout {
    index: String,
    ends: Vec<usize>,
}

impl Layout {
    pub(super) fn plan(body: &str, backtest: bool) -> Result<Self> {
        let mut layout = Self {
            index: String::new(),
            ends: Vec::new(),
        };
        if !backtest || body.len() <= BLOCK {
            if body.is_empty() || body.len() > ROW_BYTES {
                return Err(Error::BudgetExceeded);
            }
            return Ok(layout);
        }
        layout.index.push_str(PREFIX);
        let mut offset = 0;
        while offset < body.len() {
            let end = offset + boundary(&body[offset..]);
            layout.ends.push(end);
            layout
                .index
                .push_str(&sha256_hex(&body.as_bytes()[offset..end]));
            if layout.index.len() > ROW_BYTES {
                return Err(Error::BudgetExceeded);
            }
            offset = end;
        }
        Ok(layout)
    }

    pub(super) fn header<'a>(&'a self, body: &'a str) -> &'a str {
        if self.ends.is_empty() {
            body
        } else {
            &self.index
        }
    }

    pub(super) fn count(&self) -> i32 {
        // 每个目录项占 64 字节，目录已受物理行预算限制。
        self.ends.len() as i32
    }

    pub(super) fn blocks<'a>(
        &'a self,
        body: &'a str,
    ) -> impl Iterator<Item = (i32, &'a str, &'a str)> {
        self.ends.iter().enumerate().map(move |(i, &end)| {
            let start = if i == 0 { 0 } else { self.ends[i - 1] };
            let pos = PREFIX.len() + 64 * i;
            (
                (i + 1) as i32,
                &body[start..end],
                &self.index[pos..pos + 64],
            )
        })
    }
}

fn boundary(text: &str) -> usize {
    text.floor_char_boundary(BLOCK.min(text.len()))
}

// 每次只消费一条已经从当前快照读取的正文。不能按声明块数预分配整件。
pub(super) struct Reader<'a> {
    index: &'a str,
    next: usize,
    body: String,
    previous: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(index: &'a str, count: i32) -> Result<Self> {
        let pins = index.strip_prefix(PREFIX).ok_or(Error::Integrity)?;
        if count < 2
            || usize::try_from(count).ok().and_then(|n| n.checked_mul(64)) != Some(pins.len())
            || !pins.is_ascii()
        {
            return Err(Error::Integrity);
        }
        Ok(Self {
            index: pins,
            next: 0,
            body: String::new(),
            previous: 0,
        })
    }
    pub(super) fn push(&mut self, number: i32, content: &str, pin: &str) -> Result<()> {
        let offset = self.next * 64;
        let first = content.chars().next().ok_or(Error::Integrity)?;
        if number as usize != self.next + 1
            || content.len() > BLOCK
            || (self.next > 0 && self.previous + first.len_utf8() <= BLOCK)
            || self.index.get(offset..offset + 64) != Some(pin)
            || sha256_hex(content.as_bytes()) != pin
        {
            return Err(Error::Integrity);
        }
        self.body
            .try_reserve(content.len())
            .map_err(|_| Error::BudgetExceeded)?;
        self.body.push_str(content);
        self.previous = content.len();
        self.next += 1;
        Ok(())
    }
    pub(super) fn finish(self) -> Result<String> {
        if self.next * 64 != self.index.len() {
            return Err(Error::Integrity);
        }
        Ok(self.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_canonical_and_bound_to_their_position() {
        let body = format!("{}成交{}尾", "a".repeat(BLOCK - 1), "b".repeat(BLOCK));
        let layout = Layout::plan(&body, true).unwrap();
        assert_eq!(layout.count(), 3);
        let chunks: Vec<_> = layout.blocks(&body).collect();
        let index = layout.header(&body);
        assert_eq!(chunks[0].1.len(), BLOCK - 1);
        let reader = || Reader::new(index, 3).unwrap();
        let mut replay = reader();
        for &(i, part, pin) in &chunks {
            replay.push(i, part, pin).unwrap();
        }
        assert_eq!(replay.finish().unwrap(), body);
        assert!(Reader::new(index, 2).is_err());
        assert!(reader().push(2, chunks[1].1, chunks[1].2).is_err());
        assert!(reader().push(1, chunks[1].1, chunks[1].2).is_err());
        assert!(reader().push(1, "replaced", chunks[0].2).is_err());
        let mut missing = reader();
        missing.push(1, chunks[0].1, chunks[0].2).unwrap();
        assert!(missing.push(1, chunks[0].1, chunks[0].2).is_err());
        assert!(missing.finish().is_err());
    }

    #[test]
    fn single_member_above_128_mib_roundtrips_in_bounded_rows() {
        let mut body = "a".repeat((128 << 20) + 1);
        body.replace_range(0..1, "b");
        let layout = Layout::plan(&body, true).unwrap();
        assert_eq!(layout.count(), 33);
        let mut reader = Reader::new(layout.header(&body), layout.count()).unwrap();
        for (n, part, pin) in layout.blocks(&body) {
            assert!(part.len() <= BLOCK);
            reader.push(n, part, pin).unwrap();
        }
        assert_eq!(reader.finish().unwrap(), body);
    }
}
