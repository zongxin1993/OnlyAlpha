//! 只读解析测试转发端收到的 PostgreSQL 二进制参数。未知编码一律中止本例。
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

// 每条转发连接独占一份。只有已执行并由服务器确认插入一行的原事务可命中屏障。
#[derive(Default)]
pub(super) enum ClaimTrace {
    #[default]
    Idle,
    Writing,
    Parsed(Vec<u8>),
    Bound(Vec<u8>, Claim),
    Executing(Claim),
    Inserted(Claim),
    Committing(Claim),
}

const BEGIN: &[u8] = b"START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE\0";
// 独立核对完整认领语句，防止同类型的身份或修订参数互换后仍命中提交屏障。
// $1 至 $6 依次绑定 Attempt、Run、尝试号、Worker、Run 修订和围栏。
const RESEARCH_INSERT_SHA256: &str =
    "3b5f0e9787b51b1bb20117140d3bd24595bb56d19ea45bf995d59ed338571582";

impl ClaimTrace {
    pub(super) fn request(
        &mut self,
        tag: u8,
        mut data: &[u8],
    ) -> Result<Option<Claim>, &'static str> {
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
                ) => {}
            (b'Q', _) => return Err("认领事务提前结束或被替换"),
            (b'P', _) => {
                let statement = name(&mut data);
                let sql = name(&mut data);
                if crate::sha256(sql) == RESEARCH_INSERT_SHA256 {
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
                let args = parameters(data, 6);
                let id = |index: usize| {
                    let value = std::str::from_utf8(args[index].unwrap()).unwrap();
                    crate::CommandId::parse(value).expect("认领身份不是规范 UUID4");
                    value.to_owned()
                };
                let claim = Claim {
                    attempt: id(0),
                    run: id(1),
                    number: i32::from_be_bytes(args[2].unwrap().try_into().unwrap()),
                    worker: id(3),
                    revision: i64::from_be_bytes(args[4].unwrap().try_into().unwrap()),
                    fence: i64::from_be_bytes(args[5].unwrap().try_into().unwrap()),
                };
                *self = Self::Bound(portal.to_vec(), claim);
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

    pub(super) fn response(&mut self, tag: u8, data: &[u8]) -> Result<Option<Claim>, &'static str> {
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
}
