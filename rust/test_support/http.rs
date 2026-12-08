use std::collections::HashMap;

use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

pub struct Request {
    pub line: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

pub struct MockHttp {
    pub origin: String,
    task: JoinHandle<()>,
}

impl MockHttp {
    pub async fn start(
        handler: impl Fn(Request) -> (u16, Value) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let handler = std::sync::Arc::new(handler);
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let handler = handler.clone();
                tokio::spawn(async move {
                    serve(socket, &*handler).await.unwrap();
                });
            }
        });
        Ok(Self { origin, task })
    }
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    socket: TcpStream,
    handler: &impl Fn(Request) -> (u16, Value),
) -> std::io::Result<()> {
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await?;
    let mut headers = HashMap::new();
    loop {
        let mut header = String::new();
        if socket.read_line(&mut header).await? == 0 || header == "\r\n" {
            break;
        }
        if let Some((key, value)) = header.split_once(':') {
            headers.insert(key.to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let size = headers
        .get("content-length")
        .and_then(|length| length.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; size];
    socket.read_exact(&mut body).await?;
    let (status, reply) = handler(Request {
        line,
        headers,
        body: String::from_utf8(body).unwrap(),
    });
    let reply = reply.to_string();
    let reason = if status == 200 { "OK" } else { "Error" };
    socket.write_all(format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).await?;
    Ok(())
}
