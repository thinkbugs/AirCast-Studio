//! The client half of app-to-app transfer: one streaming multipart POST to a
//! peer's `/upload`. No HTTP crate for one request — the server already streams
//! the body to disk, so this side streams the file out of it.

use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub async fn send_file(host: &str, port: u16, path: &Path) -> Result<String, String> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .ok_or_else(|| "这个路径不是文件".to_string())?;
    let bytes = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("读取文件失败：{error}"))?
        .len();
    let boundary = format!("----AirCastStudio{}", std::process::id());
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let tail = format!("\r\n--{boundary}--\r\n");
    let body_len = head.len() as u64 + bytes + tail.len() as u64;

    let mut stream = TcpStream::connect((host, port))
        .await
        .map_err(|error| format!("连不上 {host}:{port}：{error}"))?;
    let request = format!(
        "POST /upload HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n{head}"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|error| error.to_string())?;

    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| format!("打开文件失败：{error}"))?;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer).await.map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        stream
            .write_all(&buffer[..read])
            .await
            .map_err(|error| format!("发送中断：{error}"))?;
    }
    stream
        .write_all(tail.as_bytes())
        .await
        .map_err(|error| error.to_string())?;
    stream.flush().await.map_err(|error| error.to_string())?;

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .map_err(|error| format!("等待对端确认失败：{error}"))?;
    let text = String::from_utf8_lossy(&response);
    let status = text
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    if status != "200" {
        return Err(format!("对端拒绝了文件（HTTP {status}）"));
    }
    Ok(text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.trim().to_string())
        .unwrap_or_else(|| "已送达".to_string()))
}
