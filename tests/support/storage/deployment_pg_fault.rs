//! One connection to the paired store for the release recovery test.
use std::{
    io::{self, Write},
    net::Ipv4Addr,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

use super::{
    WAIT,
    admission_recovery::{read_frame, write_frame},
};

pub(super) async fn run() {
    let upstream = (Ipv4Addr::LOCALHOST, 25433);
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    let port = line.trim_end().parse::<u16>().unwrap();
    assert!(port >= 49152);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    writeln!(
        io::stderr().lock(),
        "release relay listening {}",
        listener.local_addr().unwrap().port()
    )
    .unwrap();
    timeout(WAIT, async {
        let (connection, _) = listener.accept().await?;
        intercept_release_commit(connection, TcpStream::connect(upstream).await?).await
    })
    .await
    .expect("等待正式发行 COMMIT 超时")
    .expect("未确认正式发行 COMMIT 命令标签");
    writeln!(io::stderr().lock(), "release COMMIT withheld").unwrap();
}

async fn intercept_release_commit(client: TcpStream, upstream: TcpStream) -> io::Result<()> {
    let (mut request, mut response) = client.into_split();
    let (mut result, mut query) = upstream.into_split();
    let size = request.read_u32().await?;
    if !(8..=65536).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut startup = vec![0; size as usize - 4];
    request.read_exact(&mut startup).await?;
    query.write_u32(size).await?;
    query.write_all(&startup).await?;

    let (written, mut saw_write) = oneshot::channel();
    let writing = async {
        let mut written = Some(written);
        loop {
            let (tag, body) = read_frame(&mut request).await?;
            const SQL: &[u8] = b"INSERT INTO public.backtest_release_issuance";
            if matches!(tag, b'P' | b'Q')
                && body.windows(SQL.len()).any(|part| part == SQL)
                && let Some(written) = written.take()
            {
                let _ = written.send(());
            }
            write_frame(&mut query, tag, &body).await?;
        }
    };
    let receiving = async {
        let mut inserted = false;
        loop {
            let (tag, body) = read_frame(&mut result).await?;
            if tag == b'C' && body == b"INSERT 0 1\0" && saw_write.try_recv().is_ok() {
                inserted = true;
            }
            if inserted && tag == b'C' && body == b"COMMIT\0" {
                return Ok(());
            }
            write_frame(&mut response, tag, &body).await?;
        }
    };
    tokio::select! {
        result = writing => result,
        result = receiving => result,
    }
}
