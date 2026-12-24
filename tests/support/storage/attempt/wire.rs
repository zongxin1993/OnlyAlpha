//! 只读解析测试转发端收到的 PostgreSQL 二进制参数。未知编码一律中止本例。

// 整日回测的单个结果正文可超过通用代理的 16 MiB 控制帧上限。
// 仅对该方向的 Bind 或 DataRow 流式透传。128 MiB 正文之外只容纳描述符和帧头。
#[cfg(target_os = "linux")]
pub(super) async fn control_frame(
    src: &mut (impl tokio::io::AsyncRead + Unpin),
    dst: &mut (impl tokio::io::AsyncWrite + Unpin),
    payload: Option<u8>,
) -> std::io::Result<(u8, Vec<u8>)> {
    use std::io::ErrorKind;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(payload) = payload else {
        return crate::admission_recovery::read_frame(src).await;
    };
    loop {
        let mut header = [0; 5];
        src.read_exact(&mut header).await?;
        let bytes = u32::from_be_bytes(header[1..].try_into().unwrap())
            .checked_sub(4)
            .ok_or(ErrorKind::InvalidData)?;
        if bytes <= 16 * 1024 * 1024 {
            return crate::admission_recovery::read_frame(&mut header.as_slice().chain(src)).await;
        }
        if header[0] != payload || bytes > (128 << 20) + (16 << 10) {
            return Err(ErrorKind::InvalidData.into());
        }
        dst.write_all(&header).await?;
        let n = u64::from(bytes);
        if tokio::io::copy(&mut (&mut *src).take(n), dst).await? != n {
            return Err(ErrorKind::UnexpectedEof.into());
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn check_member_stream() {
    use std::io::ErrorKind;
    use tokio::io::{AsyncReadExt, repeat, sink};
    const SIZE: u32 = (16 << 20) + 1;
    let frame = |tag, size: u32| [vec![tag], (size + 4).to_be_bytes().to_vec()].concat();
    for tag in [b'B', b'D'] {
        let header = frame(tag, SIZE);
        let mut src = header
            .as_slice()
            .chain(repeat(42).take(u64::from(SIZE)))
            .chain(b"C\0\0\0\x0bCOMMIT\0".as_slice());
        let (mut tx, mut rx) = tokio::io::duplex(64 << 10);
        let (control, ()) = tokio::join!(control_frame(&mut src, &mut tx, Some(tag)), async {
            let mut actual = [0; 5];
            rx.read_exact(&mut actual).await.unwrap();
            assert_eq!(&actual, header.as_slice());
            let mut left = SIZE as usize;
            let mut chunk = [0; 8192];
            while left != 0 {
                let len = left.min(chunk.len());
                rx.read_exact(&mut chunk[..len]).await.unwrap();
                assert!(chunk[..len].iter().all(|&b| b == 42));
                left -= len;
            }
        });
        assert_eq!(control.unwrap(), (b'C', b"COMMIT\0".to_vec()));
        for (message, error) in [
            (frame(tag, SIZE), ErrorKind::UnexpectedEof),
            (frame(b'Q', SIZE), ErrorKind::InvalidData),
            (frame(tag, 129 << 20), ErrorKind::InvalidData),
        ] {
            assert_eq!(
                control_frame(&mut message.as_slice(), &mut sink(), Some(tag))
                    .await
                    .unwrap_err()
                    .kind(),
                error
            );
        }
    }
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> &'a [u8] {
    let (value, rest) = data.split_at(n);
    *data = rest;
    value
}

pub(super) fn name<'a>(data: &mut &'a [u8]) -> &'a [u8] {
    let len = data.iter().position(|b| *b == 0).unwrap();
    &take(data, len + 1)[..len]
}

pub(super) fn fields<'a>(data: &mut &'a [u8], n: usize) -> Vec<Option<&'a [u8]>> {
    assert_eq!(take(data, 2), (n as u16).to_be_bytes());
    (0..n)
        .map(|_| {
            let len = i32::from_be_bytes(take(data, 4).try_into().unwrap());
            (len != -1).then(|| take(data, len.try_into().unwrap()))
        })
        .collect()
}

pub(super) fn parameters(mut data: &[u8], count: usize) -> Vec<Option<&[u8]>> {
    let formats = u16::from_be_bytes(take(&mut data, 2).try_into().unwrap());
    assert_eq!(usize::from(formats), count);
    for _ in 0..formats {
        assert_eq!(take(&mut data, 2), [0, 1]);
    }
    let values = fields(&mut data, count);
    assert_eq!(data, [0, 1, 0, 1], "目标查询必须返回二进制列");
    values
}

// 只有收到实际终结语句对应的 Bind，才能证明 Worker 接受了原拒绝。
// 参数属于同一次持权检查。触发 COMMIT 屏障前保留原 Run、Attempt 和围栏身份。
#[cfg(target_os = "linux")]
pub(super) fn rejected_attempt(statement: &[u8], mut bind: &[u8]) -> (String, String, i64) {
    name(&mut bind);
    assert_eq!(name(&mut bind), statement);
    let args = parameters(bind, 10);
    assert_eq!(args[3].unwrap(), 1_i32.to_be_bytes());
    assert_eq!(args[5].unwrap(), b"RUNNING");
    assert_eq!(args[7].unwrap(), b"FAILED");
    assert_eq!(args[8].unwrap(), b"BACKTEST_EXECUTION_REJECTED");
    assert_eq!(args[9].unwrap(), "回测执行未通过确定性校验".as_bytes());
    (
        std::str::from_utf8(args[0].unwrap()).unwrap().to_owned(),
        std::str::from_utf8(args[1].unwrap()).unwrap().to_owned(),
        i64::from_be_bytes(args[6].unwrap().try_into().unwrap()),
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Claim {
    pub run: String,
    pub attempt: String,
    pub worker: String,
    pub number: i32,
    pub revision: i64,
    pub fence: i64,
}

impl Claim {
    pub(super) fn matches_queue(
        &self,
        run: &str,
        state: &str,
        revision: i64,
        prior: &[onlyalpha_json::Value],
    ) -> bool {
        // 研究作业只有首次认领改变 Run 修订号，后续围栏等于新尝试号。
        matches!(
            (state, revision, prior.len()),
            ("QUEUED", 0, 0) | ("RUNNING", 1, 1..=2)
        ) && self.run == run
            && self.number as usize == prior.len() + 1
            && self.revision == revision + i64::from(state == "QUEUED")
            && self.fence == i64::from(self.number)
            && prior.iter().enumerate().all(|(index, row)| {
                row["run_id"] == run
                    && row["attempt_number"] == index + 1
                    && row["state"]
                        == if index + 1 == prior.len() {
                            "ACTIVE"
                        } else {
                            "EXPIRED"
                        }
                    && row["attempt_id"]
                        .as_str()
                        .is_some_and(|id| id != self.attempt)
                    && row["worker_instance_id"]
                        .as_str()
                        .is_some_and(|id| id != self.worker)
            })
    }
}

pub(super) type ClaimTrace = WriteTrace<Claim>;
pub(super) type PublicationTrace = WriteTrace<Publication>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Publication {
    pub kind: String,
    pub run: String,
    pub attempt: String,
    pub worker: String,
    pub number: i32,
    pub fence: i64,
    pub binding: String,
    pub fingerprint: String,
}

impl Publication {
    pub(super) fn assert_candidate(&self, events: &[onlyalpha_json::Value]) {
        let mut matches = events.iter().filter(|e| e["event"] == "candidate_verified");
        let event = matches.next().expect("发布前没有复核候选");
        assert!(matches.next().is_none());
        assert_eq!(event["kind"], self.kind);
        assert_eq!(event["run_id"], self.run);
        assert_eq!(event["attempt_id"], self.attempt);
        assert_eq!(event["worker_id"], self.worker);
        assert_eq!(event["attempt_number"], self.number);
        assert_eq!(event["fencing_token"], self.fence);
        let mut unknown = events
            .iter()
            .filter(|e| e["event"] == "publication_unknown");
        let result = unknown.next().expect("未向调用端报告提交未知");
        assert!(unknown.next().is_none());
        assert_eq!(result["attempt_id"], self.attempt);
        assert_eq!(result["run_id"], self.run);
        assert!(!events.iter().any(|e| e["event"] == "published"));
    }
}

// 每条转发连接独占一份。只有已执行并由服务器确认插入一行的原事务可命中屏障。
#[derive(Default)]
pub(super) enum WriteTrace<T> {
    #[default]
    Idle,
    Writing,
    Parsed(Vec<u8>),
    Bound(Vec<u8>, T),
    Executing(T),
    Inserted(T),
    Committing(T),
}

const BEGIN: &[u8] = b"START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE\0";
// 独立核对完整认领语句，防止同类型的身份或修订参数互换后仍命中提交屏障。
// $1 至 $6 依次绑定 Attempt、Run、尝试号、Worker、Run 修订和围栏。
const RESEARCH_INSERT_SHA256: &str =
    "3b5f0e9787b51b1bb20117140d3bd24595bb56d19ea45bf995d59ed338571582";

pub(super) trait Insert: Clone {
    const RESTORE_ROLE: bool = false;
    fn matches(sql: &[u8]) -> bool;
    fn identity(data: &[u8]) -> Self;
}

impl Insert for Claim {
    fn matches(sql: &[u8]) -> bool {
        crate::sha256(sql) == RESEARCH_INSERT_SHA256
    }

    fn identity(data: &[u8]) -> Self {
        let args = parameters(data, 6);
        let id = |index: usize| {
            let value = std::str::from_utf8(args[index].unwrap()).unwrap();
            crate::CommandId::parse(value).expect("认领身份不是规范 UUID4");
            value.to_owned()
        };
        Claim {
            attempt: id(0),
            run: id(1),
            number: i32::from_be_bytes(args[2].unwrap().try_into().unwrap()),
            worker: id(3),
            revision: i64::from_be_bytes(args[4].unwrap().try_into().unwrap()),
            fence: i64::from_be_bytes(args[5].unwrap().try_into().unwrap()),
        }
    }
}

impl Insert for Publication {
    const RESTORE_ROLE: bool = true;

    fn matches(sql: &[u8]) -> bool {
        let Some(rest) = sql.strip_prefix(b"INSERT INTO public.job_publication") else {
            return false;
        };
        rest.iter().copied().filter(|b| !b.is_ascii_whitespace()).eq(
            b"(job_kind,run_id,attempt_id,worker_id,attempt_number,fence,binding_fingerprint,publication_fingerprint,manifest_payload)VALUES($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,$6,$7,$8,$9)".iter().copied())
    }

    fn identity(data: &[u8]) -> Self {
        let args = parameters(data, 9);
        let text = |i: usize| std::str::from_utf8(args[i].unwrap()).unwrap().to_owned();
        let fingerprint = text(7);
        assert_eq!(fingerprint, crate::sha256(args[8].unwrap()));
        Self {
            kind: text(0),
            run: text(1),
            attempt: text(2),
            worker: text(3),
            number: i32::from_be_bytes(args[4].unwrap().try_into().unwrap()),
            fence: i64::from_be_bytes(args[5].unwrap().try_into().unwrap()),
            binding: text(6),
            fingerprint,
        }
    }
}

impl<T: Insert> WriteTrace<T> {
    pub(super) fn request(&mut self, tag: u8, mut data: &[u8]) -> Result<Option<T>, &'static str> {
        match (tag, &*self) {
            (b'Q', Self::Inserted(claim)) if data == b"COMMIT\0" => {
                let claim = claim.clone();
                *self = Self::Committing(claim.clone());
                return Ok(Some(claim));
            }
            (b'Q', Self::Idle | Self::Writing) => {
                if data == BEGIN {
                    *self = Self::Writing;
                } else if matches!(data, b"COMMIT\0" | b"ROLLBACK\0") {
                    *self = Self::Idle;
                }
            }
            (b'Q', Self::Inserted(_))
                if matches!(
                    data,
                    b"SET CONSTRAINTS ALL IMMEDIATE\0" | b"SET LOCAL synchronous_commit = 'on'\0"
                ) || (T::RESTORE_ROLE && data == b"SET LOCAL ROLE NONE\0") => {}
            (b'Q', _) => return Err("认领事务提前结束或被替换"),
            (b'P', _) => {
                let statement = name(&mut data);
                let sql = name(&mut data);
                if T::matches(sql) {
                    if !matches!(self, Self::Writing) || data != [0, 0] || statement.is_empty() {
                        return Err("认领语句没有唯一的写事务");
                    }
                    *self = Self::Parsed(statement.to_vec());
                } else if matches!(self, Self::Parsed(_) | Self::Bound(..) | Self::Executing(_)) {
                    return Err("原认领语句未执行完毕");
                }
            }
            (b'B', Self::Parsed(statement)) => {
                let portal = name(&mut data);
                if name(&mut data) != statement {
                    return Err("认领 Bind 不属于原语句");
                }
                *self = Self::Bound(portal.to_vec(), T::identity(data));
            }
            (b'E', Self::Bound(portal, claim)) => {
                if name(&mut data) != portal || data != [0; 4] {
                    return Err("认领 Execute 不属于原 Bind");
                }
                *self = Self::Executing(claim.clone());
            }
            (b'B' | b'E', Self::Parsed(_) | Self::Bound(..) | Self::Executing(_)) => {
                return Err("认领 Bind 或 Execute 错序");
            }
            _ => {}
        }
        Ok(None)
    }

    pub(super) fn response(&mut self, tag: u8, data: &[u8]) -> Result<Option<T>, &'static str> {
        match (tag, &*self) {
            (b'C', Self::Executing(claim)) if data == b"INSERT 0 1\0" => {
                *self = Self::Inserted(claim.clone());
            }
            (b'C', Self::Committing(claim)) if data == b"COMMIT\0" => {
                let committed = claim.clone();
                *self = Self::Idle;
                return Ok(Some(committed));
            }
            (b'C', Self::Executing(_) | Self::Committing(_)) => {
                return Err("原认领执行或提交回执不符");
            }
            (b'C', Self::Inserted(_)) if matches!(data, b"COMMIT\0" | b"ROLLBACK\0") => {
                return Err("原认领缺少对应提交请求");
            }
            (b'Z', Self::Parsed(_) | Self::Bound(..) | Self::Executing(_) | Self::Inserted(_))
                if data != b"T" =>
            {
                return Err("原认领已不在有效事务中");
            }
            (b'E', _) => *self = Self::Idle,
            _ => {}
        }
        Ok(None)
    }
}

pub(super) fn check_claim_trace() {
    use onlyalpha_json::json;
    let claim = Claim {
        attempt: "11111111-1111-4111-8111-111111111111".into(),
        run: "22222222-2222-4222-8222-222222222222".into(),
        worker: "33333333-3333-4333-8333-333333333333".into(),
        number: 2,
        revision: 1,
        fence: 2,
    };
    let prior = [
        json!({"run_id":claim.run, "attempt_number":1, "state":"ACTIVE",
        "attempt_id":"44444444-4444-4444-8444-444444444444",
        "worker_instance_id":"55555555-5555-4555-8555-555555555555"}),
    ];
    let matches = |c: &Claim| c.matches_queue(&claim.run, "RUNNING", 1, &prior);
    assert!(matches(&claim));
    for changed in [
        Claim {
            run: claim.worker.clone(),
            ..claim.clone()
        },
        Claim {
            attempt: prior[0]["attempt_id"].as_str().unwrap().into(),
            ..claim.clone()
        },
        Claim {
            worker: prior[0]["worker_instance_id"].as_str().unwrap().into(),
            ..claim.clone()
        },
        Claim {
            number: 1,
            ..claim.clone()
        },
        Claim {
            revision: 2,
            ..claim.clone()
        },
        Claim {
            fence: 1,
            ..claim.clone()
        },
    ] {
        assert!(!matches(&changed));
    }
    assert!(
        Claim {
            number: 1,
            fence: 1,
            ..claim.clone()
        }
        .matches_queue(&claim.run, "QUEUED", 0, &[])
    );

    let sql = crate::claim_sql::insert(crate::RunCommandKind::Research);
    let spot = crate::claim_sql::insert(crate::RunCommandKind::Backtest);
    assert_eq!(crate::sha256(sql.as_bytes()), RESEARCH_INSERT_SHA256);
    assert_eq!(
        crate::sha256(spot.as_bytes()),
        "599b525d1a71be8f3aca2832345b311d481c3d22bf8c233be94dc1af46782945"
    );
    let prepare = |sql: &str| [b"s1\0".as_slice(), sql.as_bytes(), b"\0\0\0"].concat();
    let parse = prepare(&sql);
    assert_eq!(
        ClaimTrace::default().request(b'P', &prepare(&spot)),
        Ok(None)
    );
    let mut bind = b"\0s1\0\0\x06".to_vec();
    bind.extend([0, 1].repeat(6));
    bind.extend(6_u16.to_be_bytes());
    for arg in [
        claim.attempt.as_bytes(),
        claim.run.as_bytes(),
        &claim.number.to_be_bytes(),
        claim.worker.as_bytes(),
        &claim.revision.to_be_bytes(),
        &claim.fence.to_be_bytes(),
    ] {
        bind.extend((arg.len() as u32).to_be_bytes());
        bind.extend(arg);
    }
    bind.extend([0, 1, 0, 1]);
    let parsed = || {
        let mut trace = ClaimTrace::default();
        assert_eq!(trace.request(b'Q', BEGIN), Ok(None));
        assert_eq!(trace.request(b'P', &parse), Ok(None));
        trace
    };
    let bound = || {
        let mut trace = parsed();
        assert_eq!(trace.request(b'B', &bind), Ok(None));
        trace
    };
    let executed = || {
        let mut trace = bound();
        assert_eq!(trace.request(b'E', &[0; 5]), Ok(None));
        trace
    };
    let inserted = || {
        let mut trace = executed();
        assert_eq!(trace.response(b'C', b"INSERT 0 1\0"), Ok(None));
        trace
    };
    let commit = b"COMMIT\0";
    let mut trace = inserted();
    assert_eq!(trace.response(b'Z', b"T"), Ok(None));
    assert_eq!(
        trace.request(b'Q', b"SET CONSTRAINTS ALL IMMEDIATE\0"),
        Ok(None)
    );
    assert_eq!(trace.response(b'C', b"SET CONSTRAINTS\0"), Ok(None));
    assert_eq!(trace.request(b'Q', commit), Ok(Some(claim.clone())));
    assert_eq!(ClaimTrace::default().response(b'C', commit), Ok(None));
    assert_eq!(trace.response(b'C', commit), Ok(Some(claim)));
    assert_eq!(trace.response(b'C', commit), Ok(None));
    for mut incomplete in [parsed(), bound(), executed()] {
        assert!(incomplete.request(b'Q', commit).is_err());
    }
    assert!(parsed().request(b'B', b"\0s2\0").is_err());
    assert!(bound().request(b'E', b"other\0\0\0\0\0").is_err());
    assert!(executed().response(b'C', b"INSERT 0 0\0").is_err());
    assert!(inserted().response(b'C', commit).is_err());
    assert!(inserted().response(b'Z', b"I").is_err());
    assert!(ClaimTrace::default().request(b'P', &parse).is_err());
    let mut unrelated = ClaimTrace::default();
    let mut changed = parse.clone();
    let index = changed.windows(2).position(|part| part == b"$4").unwrap();
    changed[index + 1] = b'1';
    assert_eq!(unrelated.request(b'Q', BEGIN), Ok(None));
    assert_eq!(unrelated.request(b'P', &changed), Ok(None));
    assert_eq!(unrelated.request(b'B', &bind), Ok(None));
    assert_eq!(unrelated.request(b'E', &[0; 5]), Ok(None));
    assert_eq!(unrelated.response(b'C', b"INSERT 0 1\0"), Ok(None));
    assert_eq!(unrelated.request(b'Q', commit), Ok(None));
    assert_eq!(unrelated.response(b'C', commit), Ok(None));
    assert!(inserted().request(b'Q', b"ROLLBACK\0").is_err());
    let mut aborted = inserted();
    assert!(aborted.request(b'Q', commit).unwrap().is_some());
    assert!(aborted.response(b'C', b"ROLLBACK\0").is_err());
    check_publication_trace();
}

fn check_publication_trace() {
    let sql = b"s2\0INSERT INTO public.job_publication
        (job_kind,run_id,attempt_id,worker_id,attempt_number,fence,binding_fingerprint,
            publication_fingerprint,manifest_payload)
        VALUES ($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,$6,$7,$8,$9)\0\0\0";
    let proof = Publication {
        kind: "BACKTEST".into(),
        run: "22222222-2222-4222-8222-222222222222".into(),
        attempt: "11111111-1111-4111-8111-111111111111".into(),
        worker: "33333333-3333-4333-8333-333333333333".into(),
        number: 2,
        fence: 7,
        binding: "a".repeat(64),
        fingerprint: crate::sha256(b"{}"),
    };
    let mut bind = b"\0s2\0\0\x09".to_vec();
    bind.extend([0, 1].repeat(9));
    bind.extend(9_u16.to_be_bytes());
    for arg in [
        proof.kind.as_bytes(),
        proof.run.as_bytes(),
        proof.attempt.as_bytes(),
        proof.worker.as_bytes(),
        &proof.number.to_be_bytes(),
        &proof.fence.to_be_bytes(),
        proof.binding.as_bytes(),
        proof.fingerprint.as_bytes(),
        b"{}",
    ] {
        bind.extend((arg.len() as u32).to_be_bytes());
        bind.extend(arg);
    }
    bind.extend([0, 1, 0, 1]);
    let execute = |sql: &[u8]| {
        let mut trace = PublicationTrace::default();
        assert_eq!(trace.request(b'Q', BEGIN), Ok(None));
        assert_eq!(trace.request(b'P', sql), Ok(None));
        assert_eq!(trace.request(b'B', &bind), Ok(None));
        assert_eq!(trace.request(b'E', &[0; 5]), Ok(None));
        trace
    };
    let commit = b"COMMIT\0";
    let mut trace = execute(sql);
    assert_eq!(trace.response(b'C', b"INSERT 0 1\0"), Ok(None));
    assert_eq!(trace.response(b'C', b"UPDATE 1\0"), Ok(None));
    assert_eq!(trace.request(b'Q', b"SET LOCAL ROLE NONE\0"), Ok(None));
    assert_eq!(trace.request(b'Q', commit), Ok(Some(proof.clone())));
    assert_eq!(trace.response(b'C', commit), Ok(Some(proof.clone())));
    proof.assert_candidate(&[
        onlyalpha_json::json!({
            "event":"candidate_verified", "kind":proof.kind, "run_id":proof.run,
            "attempt_id":proof.attempt, "worker_id":proof.worker,
            "attempt_number":proof.number, "fencing_token":proof.fence,
        }),
        onlyalpha_json::json!({
            "event":"publication_unknown", "run_id":proof.run, "attempt_id":proof.attempt,
        }),
    ]);
    assert!(execute(sql).request(b'Q', commit).is_err());
    assert!(execute(sql).response(b'C', b"INSERT 0 0\0").is_err());
    let mut changed = sql.to_vec();
    let index = changed.windows(2).position(|part| part == b"$7").unwrap();
    changed[index + 1] = b'8';
    let mut unrelated = execute(&changed);
    assert_eq!(unrelated.response(b'C', b"INSERT 0 1\0"), Ok(None));
    assert_eq!(unrelated.request(b'Q', commit), Ok(None));
    assert_eq!(unrelated.response(b'C', commit), Ok(None));
}
