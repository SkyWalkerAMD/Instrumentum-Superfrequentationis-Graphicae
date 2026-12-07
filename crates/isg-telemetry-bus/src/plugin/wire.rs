use crate::boottime_ns;
use isg_protocol::{parse_json, write_frame, ErrorKind, IsgError, IsgResult, MAX_FRAME};
use nix::libc;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;
use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::time::{timeout, Instant};

const MAX_ID: u32 = i32::MAX as u32;

pub(super) fn io_error(e: io::Error) -> IsgError {
    let kind = match e.kind() {
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::ConnectionReset => ErrorKind::Unavailable,
        io::ErrorKind::InvalidData => ErrorKind::Invalid,
        _ => ErrorKind::Io,
    };
    IsgError::new(kind, e.to_string())
}

pub(super) fn decode<T: DeserializeOwned>(v: Value) -> IsgResult<T> {
    serde_json::from_value(v).map_err(|e| IsgError::invalid(e.to_string()))
}

#[derive(Debug)]
pub(super) enum Fault {
    Changed,
    Fatal(IsgError),
}

impl Fault {
    pub(super) fn into_error(self) -> IsgError {
        match self {
            Self::Changed => IsgError::new(ErrorKind::Unavailable, "plugin directory changed"),
            Self::Fatal(e) => e,
        }
    }
}

impl From<IsgError> for Fault {
    fn from(value: IsgError) -> Self {
        Self::Fatal(value)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginError {
    code: i32,
    message: String,
}

pub(super) struct Wire {
    stream: UnixStream,
    epoch: String,
    next_id: u32,
    pub(super) last_activity: Instant,
}

impl Wire {
    pub(super) fn new(stream: UnixStream, epoch: &str) -> Self {
        Self {
            stream,
            epoch: epoch.to_owned(),
            next_id: 1,
            last_activity: Instant::now(),
        }
    }

    pub(super) async fn call<P: Serialize>(
        &mut self,
        method: &str,
        params: &P,
        wait: Duration,
    ) -> Result<Value, Fault> {
        let id = self.next_id;
        if id > MAX_ID {
            return Err(IsgError::new(ErrorKind::Unavailable, "request IDs exhausted").into());
        }
        self.next_id += 1;
        match idle_probe(&self.stream) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(io_error(e).into()),
            Ok(()) => unreachable!(),
        }
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let start = boottime_ns()?;
        let frame = timeout(wait, async {
            write_frame(&mut self.stream, &request).await?;
            read_frame(&self.stream).await
        })
        .await
        .map_err(|_| IsgError::new(ErrorKind::Timeout, format!("{method} deadline")))?
        .map_err(io_error)?;
        self.last_activity = Instant::now();
        if boottime_ns()?.saturating_sub(start) >= wait.as_nanos() as u64 {
            return Err(IsgError::new(ErrorKind::Timeout, format!("{method} deadline")).into());
        }
        let value = parse_json(&frame, 8).map_err(|e| IsgError::invalid(e.to_string()))?;
        let Value::Object(mut obj) = value else {
            return Err(IsgError::invalid("expected response object").into());
        };
        if obj.len() != 3
            || obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || obj.get("id").and_then(Value::as_u64) != Some(u64::from(id))
        {
            return Err(IsgError::invalid("invalid or out-of-order JSON-RPC response").into());
        }
        if let Some(value) = obj.remove("error") {
            let error: PluginError = decode(value)?;
            if error.message.len() > 128 {
                return Err(IsgError::invalid("plugin error message exceeds 128 bytes").into());
            }
            return if error.code == -32001 {
                Err(Fault::Changed)
            } else {
                Err(IsgError::new(
                    ErrorKind::Unavailable,
                    format!("{method} error {}", error.code),
                )
                .into())
            };
        }
        let result = obj
            .remove("result")
            .ok_or_else(|| IsgError::invalid("missing result or error"))?;
        if result.get("provider_epoch").and_then(Value::as_str) != Some(self.epoch.as_str()) {
            return Err(IsgError::invalid("response belongs to another plugin session").into());
        }
        Ok(result)
    }

    pub(super) async fn idle_input(&self) -> IsgError {
        match self
            .stream
            .async_io(Interest::READABLE, || idle_probe(&self.stream))
            .await
        {
            Err(e) => io_error(e),
            Ok(()) => unreachable!(),
        }
    }
}

// No peer bytes are expected between requests. MSG_PEEK checks queued bytes even
// before Tokio has delivered a fresh readiness notification for this socket.
fn idle_probe(stream: &UnixStream) -> io::Result<()> {
    let mut byte = 0u8;
    loop {
        // SAFETY: byte is writable for one byte and the socket outlives the call.
        let n = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_DONTWAIT | libc::MSG_PEEK,
            )
        };
        if n > 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsolicited plugin bytes",
            ));
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "plugin disconnected",
            ));
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

async fn read_frame(stream: &UnixStream) -> io::Result<Vec<u8>> {
    let mut size = [0u8; 4];
    read_exact(stream, &mut size).await?;
    let length = u32::from_be_bytes(size) as usize;
    if !(1..=MAX_FRAME).contains(&length) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid plugin frame size",
        ));
    }
    let mut body = vec![0; length];
    read_exact(stream, &mut body).await?;
    Ok(body)
}

async fn read_exact(stream: &UnixStream, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        let count = stream
            .async_io(Interest::READABLE, || recv_bytes(stream, buf))
            .await;
        match count {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete plugin frame",
                ))
            }
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn recv_bytes(stream: &UnixStream, buf: &mut [u8]) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: msghdr is a plain C descriptor. No control buffer is supplied;
    // Linux discards and closes incoming rights and reports MSG_CTRUNC.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    // SAFETY: iov points to buf for the duration of this nonblocking call.
    let count = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    if msg.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ancillary data in plugin frame",
        ));
    }
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn framed_transport_handles_fragmented_reply_and_idle_disconnect() {
        let (host, mut meter) = UnixStream::pair().unwrap();
        let plugin = tokio::spawn(async move {
            let request = isg_protocol::read_frame(&mut meter).await.unwrap().unwrap();
            let rpc = parse_json(&request, 8).unwrap();
            let result = json!({"jsonrpc":"2.0","id":rpc["id"],"result":{
                "provider_epoch":rpc["params"]["provider_epoch"],"alive":true}});
            let data = serde_json::to_vec(&result).unwrap();
            let mut frame = (data.len() as u32).to_be_bytes().to_vec();
            frame.extend(data);
            for part in frame.chunks(7) {
                meter.write_all(part).await.unwrap();
            }
        });
        let mut wire = Wire::new(host, "fixture-epoch");
        let response = wire
            .call(
                "session.ping",
                &json!({"provider_epoch":"fixture-epoch"}),
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert_eq!(response["alive"], true);
        plugin.await.unwrap();
        assert_eq!(wire.idle_input().await.kind, ErrorKind::Unavailable);
    }
}
