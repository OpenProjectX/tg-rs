//! Persistent intermediate and abridged framing for already enrolled devices.
//! Share wire validation, replay state and RPC transactions with HTTPS.
use crate::{Shared, wire};
use axum::{
    body::{Bytes, to_bytes},
    extract::State,
    response::IntoResponse,
};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Duration, timeout},
};

pub async fn serve(listener: TcpListener, app: Shared) {
    let slots = Arc::new(tokio::sync::Semaphore::new(2048));
    let mut stop = app.shutdown.subscribe();
    loop {
        let accepted = tokio::select! {_=stop.changed()=>return,r=listener.accept()=>r};
        let Ok((stream, _)) = accepted else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let state = app.clone();
        let mut shutdown = stop.clone();
        tokio::spawn(async move {
            let _permit = permit;
            tokio::select! {_=shutdown.changed()=>(),_=connection(stream,state)=>()}
        });
    }
}
async fn connection(mut socket: TcpStream, app: Shared) -> anyhow::Result<()> {
    socket.set_nodelay(true)?;
    let abridged = timeout(Duration::from_secs(5), async {
        match socket.read_u8().await? {
            0xef => Ok(true),
            0xee if read24(&mut socket).await? == 0xeeeeee => Ok(false),
            _ => anyhow::bail!("unsupported framing"),
        }
    })
    .await??;
    loop {
        let mut first_byte = [0u8; 1];
        anyhow::ensure!(
            timeout(Duration::from_secs(120), socket.peek(&mut first_byte)).await?? == 1
        );
        let data = timeout(Duration::from_secs(10), async {
            let size = if abridged {
                let first = socket.read_u8().await?;
                let words = match first {
                    127 => read24(&mut socket).await?,
                    1..=126 => first as u32,
                    _ => anyhow::bail!("invalid header"),
                };
                words * 4
            } else {
                socket.read_u32_le().await?
            };
            anyhow::ensure!(
                (72..=24576).contains(&size) && size % 4 == 0,
                "invalid frame length"
            );
            let mut buf = vec![0; size as usize];
            socket.read_exact(&mut buf).await?;
            Ok(Bytes::from(buf))
        })
        .await??;
        timeout(Duration::from_secs(15), async {
            let response = wire::handle(State(app.clone()), Default::default(), data)
                .await
                .into_response();
            anyhow::ensure!(response.status().is_success(), "invalid request");
            let body = to_bytes(response.into_body(), 8 * 1024 * 1024).await?;
            let size = body.len() as u32;
            if abridged {
                let words = size / 4;
                if words < 127 {
                    socket.write_u8(words as u8).await?;
                } else {
                    socket.write_u32_le((words << 8) | 127).await?;
                }
            } else {
                socket.write_u32_le(size).await?;
            }
            socket.write_all(&body).await?;
            Ok(())
        })
        .await??;
    }
}
async fn read24(stream: &mut TcpStream) -> std::io::Result<u32> {
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes[..3]).await?;
    Ok(u32::from_le_bytes(bytes))
}
