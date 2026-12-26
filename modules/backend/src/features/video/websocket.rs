use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::time::{Instant, interval_at, timeout};
use tracing::{debug, error, warn};

use crate::features::jobs::model::Owner;
use crate::features::video::connections::WsConnection;
use crate::features::video::constants::{WS_PING_INTERVAL, WS_SEND_TIMEOUT};

type Sink = SplitSink<WebSocket, Message>;

/// Sends the job updates of the owner until either side closes the connection
pub async fn serve_connection(socket: WebSocket, mut connection: WsConnection) {
  let (mut sink, mut stream) = socket.split();
  let owner = connection.owner.clone();
  let mut ping = interval_at(Instant::now() + WS_PING_INTERVAL, WS_PING_INTERVAL);
  let mut has_answered = true;

  loop {
    tokio::select! {
      update = connection.recv() => {
        let Some(update) = update else {
          close(&mut sink, &owner, close_code::AGAIN, "Connection is too slow, please reconnect").await;
          break;
        };
        let message = match serde_json::to_string(&update) {
          Ok(text) => Message::from(text),
          Err(err) => {
            error!(%owner, error = %err, "Failed to serialize job update");
            continue;
          }
        };
        if !send(&mut sink, &owner, message).await {
          break;
        }
      }
      message = stream.next() => match message {
        // Clients have nothing to say, but any message shows that they are there. Pings and close
        // messages are answered by axum
        Some(Ok(_)) => has_answered = true,
        Some(Err(err)) => {
          debug!(%owner, error = %err, "WebSocket connection was lost");
          break;
        }
        None => break,
      },
      // Finds clients that are gone without closing the connection
      _ = ping.tick() => {
        if !has_answered {
          debug!(%owner, "WebSocket client doesn't answer");
          break;
        }
        has_answered = false;
        if !send(&mut sink, &owner, Message::Ping(Default::default())).await {
          break;
        }
      }
    }
  }
}

pub async fn reject_connection(socket: WebSocket, owner: &Owner) {
  warn!(%owner, "Too many WebSocket connections");
  let (mut sink, _stream) = socket.split();
  close(
    &mut sink,
    owner,
    close_code::POLICY,
    "Too many open connections",
  )
  .await;
}

async fn close(sink: &mut Sink, owner: &Owner, code: u16, reason: &'static str) {
  let frame = CloseFrame {
    code,
    reason: reason.into(),
  };
  send(sink, owner, Message::Close(Some(frame))).await;
}

/// Returns `false` if the client is gone or doesn't read
async fn send(sink: &mut Sink, owner: &Owner, message: Message) -> bool {
  match timeout(WS_SEND_TIMEOUT, sink.send(message)).await {
    Ok(Ok(())) => true,
    Ok(Err(err)) => {
      debug!(%owner, error = %err, "Failed to send to WebSocket");
      false
    }
    Err(_) => {
      warn!(%owner, "WebSocket client doesn't read its messages");
      false
    }
  }
}
