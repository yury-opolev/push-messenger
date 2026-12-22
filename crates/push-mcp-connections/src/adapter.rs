//! Newline-delimited JSON-RPC is kept intact across the authenticated local transport.
use std::{io, time::Duration};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// The environment variable that names the bridge an adapter was started by. The adapter
/// says it when it connects, so the tray can tell that bridge about the requests.
pub const INSTANCE_ENV: &str = "PUSH_BRIDGE_INSTANCE";

pub async fn read_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    read_buffered(reader, &mut out, limit).await
}

/// The caller owns partial data so select! cancellation cannot lose a message prefix.
pub async fn read_buffered<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return if out.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::other("incomplete MCP message"))
            };
        }
        let count = chunk
            .iter()
            .position(|b| *b == b'\n')
            .map_or(chunk.len(), |n| n + 1);
        if out.len() + count > limit {
            return Err(io::Error::other("MCP message too large"));
        }
        out.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if out.last() == Some(&b'\n') {
            return Ok(Some(std::mem::take(out)));
        }
    }
}

pub fn error(id: serde_json::Value, text: &str) -> serde_json::Value {
    serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":text}})
}

pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
) -> io::Result<()> {
    let mut data = serde_json::to_vec(value)?;
    if data.len() > crate::MAX_MESSAGE {
        return Err(io::Error::other("MCP message too large"));
    }
    data.push(b'\n');
    writer.write_all(&data).await?;
    writer.flush().await
}

/// The first line an adapter sends: the connection it wants and, when it knows it, the bridge.
fn connect_line(name: &str, instance: Option<String>) -> serde_json::Value {
    match instance.filter(|id| !id.is_empty() && id.len() <= 64) {
        Some(instance) => serde_json::json!({ "connect": name, "instance": instance }),
        None => serde_json::json!({ "connect": name }),
    }
}

pub async fn run_stdio(name: &str) -> io::Result<()> {
    relay(name, tokio::io::stdin(), tokio::io::stdout()).await
}

pub async fn relay<R, W>(name: &str, input: R, mut output: W) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    relay_at(name, input, &mut output, crate::discovery_endpoint()).await
}

async fn relay_at<R, W>(
    name: &str,
    input: R,
    mut output: W,
    endpoint: Option<push_bridge_control::Endpoint>,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut input = BufReader::new(input);
    let Some(first) = read_message(&mut input, crate::MAX_MESSAGE).await? else {
        return Ok(());
    };
    let first_value: serde_json::Value = serde_json::from_slice(&first)?;
    let connected = async {
        let endpoint = endpoint.ok_or_else(|| io::Error::other("no user runtime directory"))?;
        push_bridge_control::transport::connect_same_user(&endpoint).await
    };
    let connected = tokio::time::timeout(Duration::from_secs(2), connected).await;
    let mut stream = match connected {
        Ok(Ok(stream)) => stream,
        _ => {
            write_message(
                &mut output,
                &error(
                    first_value["id"].clone(),
                    &format!("{name}: tray is not running; start the tray and sign in"),
                ),
            )
            .await?;
            return Ok(());
        }
    };
    let first_line = connect_line(name, std::env::var(INSTANCE_ENV).ok());
    write_message(&mut stream, &first_line).await?;
    stream.write_all(&first).await?;
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    let upstream = async {
        while let Some(data) = read_message(&mut input, crate::MAX_MESSAGE).await? {
            let _: serde_json::Value = serde_json::from_slice(&data)?;
            write.write_all(&data).await?;
        }
        Ok::<_, io::Error>(())
    };
    let downstream = async {
        while let Some(data) = read_message(&mut read, crate::MAX_MESSAGE).await? {
            let value: serde_json::Value = serde_json::from_slice(&data)?;
            let stop = value.get("error").is_some() && value["id"] == first_value["id"];
            output.write_all(&data).await?;
            output.flush().await?;
            if stop {
                break;
            }
        }
        Ok::<_, io::Error>(())
    };
    tokio::select! { result = upstream => result, result = downstream => result }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connect_line_names_the_bridge_only_when_it_is_known() {
        assert_eq!(
            connect_line("notes", None),
            serde_json::json!({"connect":"notes"})
        );
        assert_eq!(
            connect_line("notes", Some("0011223344556677".into())),
            serde_json::json!({"connect":"notes","instance":"0011223344556677"})
        );
        assert_eq!(
            connect_line("notes", Some("x".repeat(65))),
            serde_json::json!({"connect":"notes"})
        );
    }
    #[tokio::test]
    async fn missing_tray_answers_initialize_and_exits_without_waiting_for_stdin_eof() {
        let (mut input, adapter_input) = tokio::io::duplex(8192);
        let (output, mut reader) = tokio::io::duplex(8192);
        let task = tokio::spawn(relay_at(
            "notes",
            adapter_input,
            output,
            Some(crate::revised_tests::endpoint()),
        ));
        input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(&mut reader);
        let data =
            tokio::time::timeout(Duration::from_millis(500), read_message(&mut reader, 8192))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(value["id"], 1);
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("tray is not running")
        );
        task.await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn oversized_or_partial_json_is_bounded() {
        let mut reader = BufReader::new(&b"123456789\n"[..]);
        assert!(read_message(&mut reader, 4).await.is_err());
        let mut reader = BufReader::new(&b"{\"id\":1}"[..]);
        assert!(read_message(&mut reader, 8192).await.is_err());
    }
}
