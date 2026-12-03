use super::*;
use zeroize::Zeroizing;
pub(crate) fn subscribe_frame(
    keys: &Credentials,
    id: &str,
    timestamp: u64,
    window: u64,
) -> Result<Zeroizing<String>> {
    if !(1..=60000).contains(&window) {
        return Err(err("BINANCE_RECV_WINDOW"));
    }
    let payload = Zeroizing::new(format!(
        "apiKey={}&recvWindow={window}&timestamp={timestamp}",
        keys.key.as_str()
    ));
    let signature = keys.sign(payload.as_bytes())?;
    Ok(Zeroizing::new(json!({"id":id,"method":"userDataStream.subscribe.signature","params":{"apiKey":keys.key.as_str(),"timestamp":timestamp,"recvWindow":window,"signature":signature}}).to_string()))
}
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
pub(crate) type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
pub(crate) async fn next_text(socket: &mut Socket) -> Result<Vec<u8>> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(s))) => return Ok(s.as_bytes().to_vec()),
            Some(Ok(Message::Ping(_))) => {
                socket.flush().await.map_err(|_| err("BINANCE_WS_PONG"))?
            }
            Some(Ok(Message::Pong(_))) => (),
            _ => return Err(err("BINANCE_WS_DISCONNECTED")),
        }
    }
}
