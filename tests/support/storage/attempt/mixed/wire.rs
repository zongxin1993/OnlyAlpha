//! 只在本例的独占连接上关联 Parse、Bind、DataRow 和 CommandComplete。
//! 第一种连接只允许按原命令在取时位置替换一次返回值。分页连接全程只读观察。
use super::{BACKTEST, RESEARCH};
use crate::attempt::wire::{fields, name, parameters};
use crate::attempt::{Barrier, Fault, Queue, required};
use std::sync::Mutex;
use tokio::sync::mpsc;

const STAMP: &[u8] =
    b"SELECT to_char(instant AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                floor(extract(epoch FROM instant) * 1000)::bigint
         FROM (SELECT clock_timestamp() AS instant) AS clock";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Time {
    pub(super) text: [u8; 27],
    pub(super) millis: i64,
    pub(super) binary: [u8; 8],
}

impl Time {
    pub(super) async fn current(queue: &Queue) -> Self {
        let row = queue.client.query_one(
            "SELECT to_char(statement_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                    floor(extract(epoch FROM statement_timestamp()) * 1000)::bigint,
                    pg_catalog.timestamptz_send(statement_timestamp())", &[],
        ).await.unwrap();
        Self {
            text: row.get::<_, &str>(0).as_bytes().try_into().unwrap(),
            millis: row.get(1),
            binary: row.get::<_, &[u8]>(2).try_into().unwrap(),
        }
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.text).unwrap()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Admission {
    pub(super) kind: &'static str,
    pub(super) command: [u8; 36],
    pub(super) at: Time,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Pages {
    pub(super) runs: [[u8; 36]; 4],
    pub(super) at: [u8; 8],
}

impl Pages {
    fn check_bind(&self, data: &[u8], offset: usize) {
        let values = parameters(data, 9);
        let generation = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
        assert_eq!(values[0], Some(generation.as_bytes()));
        if offset == 0 {
            assert_eq!(values[1..7], [None; 6]);
        } else {
            assert_eq!(offset, 2);
            assert_eq!(values[1].unwrap(), self.at);
            assert_eq!(values[2].unwrap(), 1_i32.to_be_bytes());
            assert_eq!(values[3].unwrap(), self.runs[3]);
            assert_eq!(values[4].unwrap(), self.at);
            assert_eq!(values[5].unwrap(), 0_i32.to_be_bytes());
            assert_eq!(values[6].unwrap(), self.runs[1]);
        }
        assert_eq!(values[7].unwrap(), 2_i64.to_be_bytes());
        assert_eq!(values[8].unwrap(), 3_i32.to_be_bytes());
    }

    fn check_row(&self, mut data: &[u8], index: usize) {
        let row = fields(&mut data, 7);
        assert!(data.is_empty());
        assert_eq!(row[0].unwrap(), self.at);
        assert_eq!(row[1].unwrap(), i32::from(index >= 2).to_be_bytes());
        assert_eq!(row[2].unwrap(), self.runs[index]);
        assert_eq!(row[3].unwrap(), self.at);
        assert_eq!(row[4].unwrap(), 1_i32.to_be_bytes());
        assert_eq!(row[5].unwrap(), self.runs[3]);
        assert_eq!(row[6].unwrap(), [0]);
    }
}

enum Statement {
    Lock,
    Stamp,
    Page,
}

pub(in crate::attempt) struct Trace {
    fault: Fault,
    statement: Option<(Vec<u8>, Statement)>,
    writer: bool,
    locked: bool,
    active: bool,
    rows: usize,
    inserted: bool,
}

impl Trace {
    pub(in crate::attempt) fn new(fault: Fault) -> Option<Mutex<Self>> {
        matches!(fault, Fault::Admission(_) | Fault::Mixed(_)).then(|| {
            Mutex::new(Self {
                fault,
                statement: None,
                writer: false,
                locked: false,
                active: false,
                rows: 0,
                inserted: false,
            })
        })
    }

    pub(in crate::attempt) fn request(&mut self, tag: u8, mut data: &[u8]) {
        if tag == b'Q' && data.starts_with(b"START TRANSACTION") {
            self.writer = data.windows(10).any(|s| s == b"READ WRITE");
            self.locked = false;
        }
        if tag == b'P' {
            let id = name(&mut data);
            let sql = name(&mut data);
            let target = match self.fault {
                Fault::Admission(_) if self.writer && sql.starts_with(b"SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:'") => Statement::Lock,
                Fault::Admission(_) if sql == STAMP => {
                    assert!(self.writer && self.locked && self.rows == 0);
                    Statement::Stamp
                }
                Fault::Mixed(_) if sql.starts_with(b"WITH pending_jobs AS NOT MATERIALIZED") => Statement::Page,
                Fault::Admission(expected) if self.rows == 1 && !self.inserted => {
                    let prefix = match expected.kind {
                        BACKTEST => b"INSERT INTO public.backtest_run(".as_slice(),
                        RESEARCH => b"INSERT INTO public.research_run(".as_slice(),
                        _ => unreachable!(),
                    };
                    if sql.starts_with(prefix) {
                        assert!(self.writer && self.locked && !self.active);
                        self.inserted = true;
                    }
                    return;
                }
                _ => return,
            };
            assert!(self.statement.replace((id.to_vec(), target)).is_none());
        } else if tag == b'B' && self.statement.is_some() {
            let (statement, target) = self.statement.take().unwrap();
            name(&mut data);
            assert_eq!(name(&mut data), statement);
            assert!(!self.active);
            match (target, self.fault) {
                (Statement::Lock, Fault::Admission(expected)) => {
                    self.locked |= parameters(data, 1)[0].unwrap() == expected.command;
                }
                (Statement::Stamp, Fault::Admission(_)) => {
                    assert!(parameters(data, 0).is_empty());
                    self.active = true;
                }
                (Statement::Page, Fault::Mixed(expected)) => {
                    expected.check_bind(data, self.rows);
                    self.active = true;
                }
                _ => unreachable!(),
            }
        }
    }

    pub(in crate::attempt) fn response(
        &mut self,
        tag: u8,
        data: &mut [u8],
        events: &mpsc::Sender<Barrier>,
    ) -> bool {
        if self.active && tag == b'D' {
            match self.fault {
                Fault::Admission(expected) => {
                    assert_eq!(self.rows, 0);
                    let mut body = &*data;
                    let actual = fields(&mut body, 2);
                    assert!(body.is_empty());
                    assert_eq!(actual[0].unwrap().len(), expected.at.text.len());
                    assert_eq!(actual[1].unwrap().len(), 8);
                    data[6..33].copy_from_slice(&expected.at.text);
                    data[37..].copy_from_slice(&expected.at.millis.to_be_bytes());
                }
                Fault::Mixed(expected) => expected.check_row(data, self.rows),
                _ => unreachable!(),
            }
            self.rows += 1;
        }
        if self.active && tag == b'C' {
            self.active = false;
            if matches!(self.fault, Fault::Mixed(_)) {
                assert_eq!(data, b"SELECT 2\0");
                assert!(matches!(self.rows, 2 | 4));
                return true;
            }
            assert_eq!(data, b"SELECT 1\0");
            assert_eq!(self.rows, 1);
        }
        if tag == b'C' && matches!(&*data, b"COMMIT\0" | b"ROLLBACK\0") {
            if self.inserted {
                assert_eq!(data, b"COMMIT\0");
                assert_eq!(self.rows, 1);
                assert!(self.writer && self.locked && !self.active);
                events.try_send(Barrier::Stamped).unwrap();
                self.inserted = false;
            }
            self.writer = false;
            self.locked = false;
        }
        false
    }
}
