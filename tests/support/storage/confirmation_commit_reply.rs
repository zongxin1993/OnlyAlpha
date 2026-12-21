use onlyalpha::factor_confirmation::{FactorConfirmationError, FactorConfirmationService};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use super::*;

const CASE: &str =
    "confirmation_commit_reply::storage_factor_confirmation_recovers_after_lost_commit_reply";
const CHILD_COMMAND: &str = "ONLYALPHA_TEST_CONFIRMATION_COMMIT_COMMAND";
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

include!("../../issue/test_storage_confirmation_commit_reply.rs");

pub(super) fn relay_dsn(config: &Config, port: u16) -> String {
    let quote = |value: &str| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"));
    let database = quote(config.get_dbname().expect("缺少 PG 测试库"));
    let user = quote(config.get_user().expect("缺少 PG 测试身份"));
    let credential = config
        .get_password()
        .map(|value| {
            let value = std::str::from_utf8(value).expect("PG 测试凭据格式无效");
            format!(" password={}", quote(value))
        })
        .unwrap_or_default();
    let options = config
        .get_options()
        .map(|value| format!(" options={}", quote(value)))
        .unwrap_or_default();
    format!(
        "host=127.0.0.1 port={port} dbname={database} user={user} sslmode=disable{credential}{options}"
    )
}

async fn withhold_confirmation_commit(client: TcpStream, server: TcpStream) -> std::io::Result<()> {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let receive = async {
        let mut commits = 0;
        loop {
            let mut header = [0; 5];
            from_server.read_exact(&mut header).await?;
            let length =
                u32::from_be_bytes(header[1..].try_into().expect("PG 消息头固定长度")) as usize;
            let body_size = length
                .checked_sub(4)
                .filter(|size| *size <= MAX_FRAME_BYTES)
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let mut body = vec![0; body_size];
            from_server.read_exact(&mut body).await?;
            if header[0] == b'C' && body.as_slice() == b"COMMIT\0" {
                // The first two commits record the actual grant and staging input.
                // Suppress only the server's COMMIT reply for the original confirmation.
                commits += 1;
                if commits == 3 {
                    return Ok(());
                }
            }
            to_client.write_all(&header).await?;
            to_client.write_all(&body).await?;
        }
    };
    tokio::select! {
        observed = receive => observed,
        sent = tokio::io::copy(&mut from_client, &mut to_server) => {
            sent.and(Err(std::io::ErrorKind::UnexpectedEof.into()))
        }
    }
}
