//! 受控六根现货回测。请求只选择本例的固定输入，响应走实际执行用途的末帧协议。
use super::{spot_frames, spot_vector};
use crate::Stage;
use onlyalpha_json::{Value, json};
use std::io::{self, Read, Write};

pub(super) fn input(below: bool) -> Value {
    json!({"fixture":"SIX_BARS","below":below})
}

#[cfg(not(feature = "worker-completion-diagnostic"))]
pub(super) fn check_lengths() {
    use spot_frames::{Blocks, Members, lengths, response_header, success_body};
    // 私有协议每帧至多 1 MiB，扣除一个成员号和四字节序号。独立于生产分块常量。
    const PAYLOAD: usize = 1_048_571;
    let digest = crate::sha256(b"descriptor");
    let part = |name: &str, length: usize| json!({"name":name,"length":length,"sha256":digest});
    let old = 128 << 20;
    for total in [old - 1, old, old + 1] {
        let tail = b"end";
        assert_eq!(
            Members::check_meter(&digest, total - tail.len(), tail).unwrap(),
            response_header(
                &digest,
                false,
                json!([{"name":"completion","length":total,"sha256":crate::sha256(tail)}])
            )
        );
        assert_eq!(
            lengths(
                &[("a", 17), ("b", old)],
                &json!([part("a", 17), part("b", total - 17)])
            )
            .unwrap(),
            [17, total - 17]
        );
    }
    struct Unread;
    assert!(Members::check_meter(&digest, usize::MAX - 2, b"end").is_err());
    impl Read for Unread {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("元数据未通过就读取了正文")
        }
    }
    let mut request = vec![];
    spot_frames::send(&mut request, 0, b"{}").unwrap();
    let meta = json!([spot_frames::descriptor(("input", 2), b"{}").unwrap()]);
    assert_eq!(
        spot_frames::receive(&mut request.as_slice(), &[("input", 2)], &meta).unwrap(),
        [b"{}".to_vec()]
    );
    let expected = Members::Single(b"{}".to_vec());
    for size in [0, old + 1, usize::MAX] {
        let bad = response_header(&digest, false, json!([part("completion", size)]));
        assert!(success_body(&mut Unread, &bad, &digest, false, &expected).is_err());
    }
    for (size, second) in [(usize::MAX, 1), (18, 2)] {
        let parts = json!([part("a", size), part("b", second)]);
        let max = if size == 18 { 17 } else { size };
        assert!(spot_frames::receive(&mut Unread, &[("a", max), ("b", 2)], &parts).is_err());
    }
    // 单件求和合法，但 Vec<u8> 无法表示该容量，必须在读取正文前返回分配错误。
    let parts = json!([part("input", usize::MAX)]);
    let spec = [("input", usize::MAX)];
    assert_eq!(lengths(&spec, &parts).unwrap(), [usize::MAX]);
    let error = spot_frames::receive(&mut Unread, &spec, &parts).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
    for size in [
        PAYLOAD - 1,
        PAYLOAD,
        PAYLOAD + 1,
        2 * PAYLOAD,
        2 * PAYLOAD + 3,
    ] {
        let mut original = vec![b'x'; size];
        original[0] = b'"';
        original[size - 1] = b'"';
        let mut blocks = Blocks::default();
        for fragment in original.chunks(701) {
            blocks.write_all(fragment).unwrap();
        }
        let expected = Members::Spot(blocks);
        let mut wire = vec![];
        spot_frames::write_success(&mut wire, &digest, false, &expected).unwrap();
        let mut bytes = wire.as_slice();
        let header = spot_frames::read_response(&mut bytes, &digest, false)
            .unwrap()
            .unwrap();
        assert_eq!(
            header,
            response_header(
                &digest,
                false,
                json!([{"name":"completion","length":size,"sha256":crate::sha256(&original)}])
            )
        );
        let mut reference = vec![];
        for (index, row) in original.chunks(PAYLOAD).enumerate() {
            reference.extend_from_slice(&u32::try_from(row.len() + 5).unwrap().to_be_bytes());
            reference.push(0);
            reference.extend_from_slice(&u32::try_from(index).unwrap().to_be_bytes());
            reference.extend_from_slice(row);
        }
        assert_eq!(bytes, reference);
        if size >= PAYLOAD {
            assert_eq!(&bytes[..4], &1_048_576u32.to_be_bytes());
        }
        if size == PAYLOAD + 1 {
            assert_eq!(&bytes[1_048_580..], &[0, 0, 0, 6, 0, 0, 0, 0, 1, b'"']);
        }
        success_body(&mut bytes, &header, &digest, false, &expected).unwrap();
        for offset in [3, 4, 8, 9, reference.len() - 1] {
            reference[offset] ^= 1;
            assert!(
                success_body(
                    &mut reference.as_slice(),
                    &header,
                    &digest,
                    false,
                    &expected
                )
                .is_err()
            );
            reference[offset] ^= 1;
        }
        if size > PAYLOAD {
            reference[PAYLOAD + 17] = 0;
            assert!(
                success_body(
                    &mut reference.as_slice(),
                    &header,
                    &digest,
                    false,
                    &expected
                )
                .is_err()
            );
        }
    }
}

pub(super) fn write(out: &mut impl Write, digest: &str, request: &Value) -> io::Result<()> {
    let below = request["below"].as_bool().unwrap();
    let result = spot_vector::fixture(std::path::Path::new("."), below).compute();
    assert_eq!(result.is_err(), below);
    match result {
        Ok(body) => {
            spot_frames::write_success(out, digest, false, &spot_frames::Members::Single(body))
        }
        Err(error) => spot_frames::write_rejection(out, digest, error),
    }
}

pub(super) fn read(
    input: &mut impl Read,
    digest: &str,
    below: bool,
) -> io::Result<Option<Vec<u8>>> {
    // 请求已发出。父端只按本次原输入装配，不等待子进程返回，也不复用它的结果。
    let fixture = spot_vector::fixture(&spot_vector::probe_directory(), below);
    let reply = spot_frames::read_response(input, digest, false)?;
    let _verify = Stage::start("verify");
    assert_eq!(reply.is_err(), below);
    match reply {
        Ok(header) => {
            let body = fixture.compute().unwrap();
            let expected = spot_frames::Members::Single(body.clone());
            spot_frames::success_body(input, &header, digest, false, &expected)?;
            spot_vector::fixture(&spot_vector::probe_directory(), below).verify(&body);
            Ok(Some(body))
        }
        Err(error) => {
            let expected = fixture.compute().expect_err("未能独立重现拒绝");
            spot_frames::check_rejection(Some(&expected), &error)?;
            spot_vector::reject_encoding_as_execution(&error);
            assert!(spot_frames::check_rejection(None, &error).is_err());
            assert_eq!(error, expected);
            Ok(None)
        }
    }
}
