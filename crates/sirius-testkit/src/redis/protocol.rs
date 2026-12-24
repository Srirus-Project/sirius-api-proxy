//! The wire format (RESP2).

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

pub(super) enum Answer {
    Ok,
    Error(&'static str),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
}

impl Answer {
    pub(super) fn encode(self) -> Vec<u8> {
        match self {
            Self::Ok => b"+OK\r\n".to_vec(),
            Self::Error(text) => format!("-ERR {text}\r\n").into_bytes(),
            Self::Integer(value) => format!(":{value}\r\n").into_bytes(),
            Self::Bulk(None) => b"$-1\r\n".to_vec(),
            Self::Bulk(Some(bytes)) => {
                let length = format!("${}\r\n", bytes.len());
                [length.as_bytes(), &bytes, b"\r\n"].concat()
            }
        }
    }
}

/// The next command with its arguments, or nothing when the client is gone.
pub(super) async fn read_command(reader: &mut (impl AsyncBufRead + Unpin)) -> Option<Vec<Vec<u8>>> {
    let mut command = Vec::new();
    for _ in 0..read_length(reader, '*').await? {
        let mut word = vec![0; read_length(reader, '$').await? + 2];
        reader.read_exact(&mut word).await.ok()?;
        assert!(word.ends_with(b"\r\n"));
        word.truncate(word.len() - 2);
        command.push(word);
    }
    Some(command)
}

async fn read_length(reader: &mut (impl AsyncBufRead + Unpin), kind: char) -> Option<usize> {
    let mut line = String::new();
    reader.read_line(&mut line).await.ok()?;
    if line.is_empty() {
        return None;
    }
    let length = line.trim_end().strip_prefix(kind);
    Some(length.expect("not a RESP command").parse().unwrap())
}
