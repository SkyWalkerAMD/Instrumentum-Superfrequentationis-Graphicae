use super::{BandwidthSample, ComputeBackend, GpuBinding, StressPlan, TerminationReason};
use serde::{de, de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use std::fmt;
use std::io::{self, BufRead, Write};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum length of one private JSON Lines frame, including its final LF.
pub const MAX_WORKER_LINE: usize = 65_536;

/// The socket-activated hardware worker sends this before the parent starts a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerHandshake {
    Hello,
}

// An internally tagged unit variant normally ignores fields following its tag.
impl<'de> Deserialize<'de> for WorkerHandshake {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Hello;
        impl<'de> de::Visitor<'de> for Hello {
            type Value = WorkerHandshake;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(r#"the worker handshake {"type":"hello"}"#)
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut fields: A,
            ) -> Result<Self::Value, A::Error> {
                let entry = fields.next_entry::<String, String>()?;
                if matches!(entry, Some((key, value)) if key == "type" && value == "hello")
                    && fields.next_key::<de::IgnoredAny>()?.is_none()
                {
                    Ok(WorkerHandshake::Hello)
                } else {
                    Err(de::Error::custom("invalid worker handshake"))
                }
            }
        }
        deserializer.deserialize_map(Hello)
    }
}

// Serde's internally tagged enums also accept positional sequences. Require a JSON
// object before delegating field and variant validation to the derived deserializer.
macro_rules! worker_message {
    (pub enum $name:ident { $($variants:tt)* }) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        pub enum $name { $($variants)* }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                type Message = $name;
                #[derive(Deserialize)]
                #[serde(remote = "Message", tag = "type", rename_all = "snake_case", deny_unknown_fields)]
                enum Fields { $($variants)* }

                struct Object;
                impl<'de> de::Visitor<'de> for Object {
                    type Value = Message;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("a worker message object with a type tag")
                    }

                    fn visit_map<A: de::MapAccess<'de>>(self, fields: A) -> Result<Message, A::Error> {
                        Fields::deserialize(de::value::MapAccessDeserializer::new(fields))
                    }
                }
                deserializer.deserialize_map(Object)
            }
        }
    };
}

worker_message! {
    pub enum WorkerRequest {
        Start { run_id: u64, plan: StressPlan },
        Cancel { run_id: u64, binding: GpuBinding },
    }
}

worker_message! {
    pub enum WorkerEvent {
        Ready {
            run_id: u64,
            binding: GpuBinding,
            backend: ComputeBackend,
        },
        Progress {
            run_id: u64,
            binding: GpuBinding,
            completed_work: u64,
            data_errors: u64,
        },
        Final {
            run_id: u64,
            binding: GpuBinding,
            completed_work: u64,
            data_errors: u64,
            reason: TerminationReason,
            measurement: Option<BandwidthSample>,
        },
    }
}

fn oversized() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "worker frame exceeds 65536 bytes",
    )
}

/// Returns the bytes to consume and whether a complete frame or fresh EOF was seen.
fn append_chunk(line: &mut Vec<u8>, chunk: &[u8]) -> io::Result<(usize, bool)> {
    if chunk.is_empty() {
        if line.is_empty() {
            return Ok((0, true));
        }
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "worker frame ended before LF",
        ));
    }
    let remaining = MAX_WORKER_LINE - line.len();
    let window = &chunk[..remaining.min(chunk.len())];
    let end = window.iter().position(|&byte| byte == b'\n');
    let count = match end {
        Some(index) => index + 1,
        None if window.len() == remaining => return Err(oversized()),
        None => window.len(),
    };
    line.extend_from_slice(&window[..count]);
    Ok((count, end.is_some()))
}

fn decode<T: DeserializeOwned>(line: &[u8]) -> io::Result<Option<T>> {
    if line.is_empty() {
        return Ok(None);
    }
    crate::parse_json(line, 32)
        .and_then(serde_json::from_value)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn read_worker_message<R: BufRead, T: DeserializeOwned>(
    input: &mut R,
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        let (count, done) = append_chunk(&mut line, input.fill_buf()?)?;
        input.consume(count);
        if done {
            return decode(&line);
        }
    }
}

/// Keep the read future alive until it returns when other events share the connection.
/// Dropping it after a partial frame consumes those bytes.
pub async fn read_worker_message_async<R: AsyncBufRead + Unpin, T: DeserializeOwned>(
    input: &mut R,
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        let (count, done) = append_chunk(&mut line, input.fill_buf().await?)?;
        input.consume(count);
        if done {
            return decode(&line);
        }
    }
}

struct BoundedPayload(Vec<u8>);

impl Write for BoundedPayload {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_WORKER_LINE - 1 - self.0.len() {
            return Err(oversized());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let mut payload = BoundedPayload(Vec::new());
    serde_json::to_writer(&mut payload, message)?;
    payload.0.push(b'\n');
    Ok(payload.0)
}

pub fn write_worker_message<W: Write, T: Serialize>(out: &mut W, message: &T) -> io::Result<()> {
    out.write_all(&encode(message)?)?;
    out.flush()
}

pub async fn write_worker_message_async<W: AsyncWrite + Unpin, T: Serialize>(
    out: &mut W,
    message: &T,
) -> io::Result<()> {
    out.write_all(&encode(message)?).await?;
    out.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v04::{BandwidthTimeBasis, GpuVendor, StressWorkload};
    use serde_json::{json, Value};
    use std::io::{BufReader, BufWriter};

    #[test]
    fn handshake_accepts_exactly_one_tag() {
        assert_eq!(
            serde_json::to_string(&WorkerHandshake::Hello).unwrap(),
            r#"{"type":"hello"}"#
        );
        assert_eq!(
            serde_json::from_str::<WorkerHandshake>(r#"{"type":"hello"}"#).unwrap(),
            WorkerHandshake::Hello
        );
        for input in [
            "{}",
            r#"["hello"]"#,
            r#"{"type":"start"}"#,
            r#"{"type":{"hello":null}}"#,
            r#"{"type":"hello","type":"hello"}"#,
            r#"{"type":"hello","run_id":1}"#,
            r#"{"run_id":1,"type":"hello"}"#,
        ] {
            assert!(
                serde_json::from_str::<WorkerHandshake>(input).is_err(),
                "{input}"
            );
        }
        assert!(serde_json::from_value::<WorkerRequest>(json!({"type":"hello"})).is_err());
        assert!(serde_json::from_value::<WorkerEvent>(json!({"type":"hello"})).is_err());
    }

    #[test]
    fn typed_messages_round_trip_and_reject_extra_fields() {
        let binding = GpuBinding {
            bdf: "0000:03:00.0".parse().unwrap(),
            uuid: None,
            generation: u64::MAX,
            vendor: GpuVendor::Amd,
        };
        let run_id = u64::MAX;
        assert!(
            serde_json::from_value::<WorkerRequest>(json!(["cancel", run_id, &binding])).is_err()
        );
        assert!(serde_json::from_value::<WorkerEvent>(json!([
            "ready",
            run_id,
            &binding,
            "simulator"
        ]))
        .is_err());
        let plan = StressPlan {
            binding: binding.clone(),
            workload: StressWorkload::Vram,
            expected_min_work: 12,
            timeout_ms: 2000,
            seed: 7,
            require_sim: true,
        };
        fn check<T: Serialize + DeserializeOwned + Eq + fmt::Debug>(message: T, tag: &str) {
            let mut wire = serde_json::to_value(&message).unwrap();
            assert_eq!(wire["type"], tag);
            assert_eq!(serde_json::from_value::<T>(wire.clone()).unwrap(), message);
            wire["passed"] = json!(true);
            assert!(serde_json::from_value::<T>(wire).is_err());
        }
        check(WorkerRequest::Start { run_id, plan }, "start");
        check(
            WorkerRequest::Cancel {
                run_id,
                binding: binding.clone(),
            },
            "cancel",
        );
        check(
            WorkerEvent::Ready {
                run_id,
                binding: binding.clone(),
                backend: ComputeBackend::Simulator,
            },
            "ready",
        );
        check(
            WorkerEvent::Progress {
                run_id,
                binding: binding.clone(),
                completed_work: 8,
                data_errors: 1,
            },
            "progress",
        );
        check(
            WorkerEvent::Final {
                run_id,
                binding,
                completed_work: 12,
                data_errors: 1,
                reason: TerminationReason::DataMismatch,
                measurement: Some(BandwidthSample {
                    bytes: 96,
                    elapsed_ns: 10,
                    time_basis: BandwidthTimeBasis::DeviceTimestamp,
                }),
            },
            "final",
        );
    }

    #[test]
    fn exact_frame_limit_includes_lf() {
        let text = "x".repeat(MAX_WORKER_LINE - 3);
        let mut output = BufWriter::new(Vec::new());
        write_worker_message(&mut output, &text).unwrap();
        assert_eq!(output.get_ref().len(), MAX_WORKER_LINE);
        let mut input = BufReader::with_capacity(127, output.get_ref().as_slice());
        assert_eq!(read_worker_message(&mut input).unwrap(), Some(text.clone()));
        assert!(read_worker_message::<_, String>(&mut input)
            .unwrap()
            .is_none());

        let oversized_text = text + "x";
        let before = output.get_ref().clone();
        assert_eq!(
            write_worker_message(&mut output, &oversized_text)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(output.get_ref(), &before);
        let mut overlong = before;
        overlong.insert(1, b'x');
        for capacity in [2, MAX_WORKER_LINE + 1] {
            let mut input = BufReader::with_capacity(capacity, overlong.as_slice());
            assert_eq!(
                read_worker_message::<_, String>(&mut input)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn reader_consumes_one_frame_and_reports_truncation() {
        let mut input = BufReader::with_capacity(3, &b"1\n2\n3"[..]);
        assert_eq!(read_worker_message::<_, u64>(&mut input).unwrap(), Some(1));
        assert_eq!(read_worker_message::<_, u64>(&mut input).unwrap(), Some(2));
        assert_eq!(
            read_worker_message::<_, u64>(&mut input)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn reader_rejects_blank_invalid_utf8_duplicate_nested_keys_and_deep_json() {
        let deep = format!("{}0{}\n", "[".repeat(32), "]".repeat(32));
        for mut raw in [
            &b"\n"[..],
            b"\"\xff\"\n",
            b"{\"a\":{\"x\":1,\"x\":2}}\n",
            deep.as_bytes(),
        ] {
            assert_eq!(
                read_worker_message::<_, Value>(&mut raw)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[tokio::test]
    async fn async_frames_match_sync_encoding_and_validate_eof() {
        let hello = WorkerHandshake::Hello;
        let mut from_sync = Vec::new();
        write_worker_message(&mut from_sync, &hello).unwrap();
        let mut sync_input = tokio::io::BufReader::new(from_sync.as_slice());
        assert_eq!(
            read_worker_message_async::<_, WorkerHandshake>(&mut sync_input)
                .await
                .unwrap(),
            Some(hello.clone())
        );
        let (writer, reader) = tokio::io::duplex(128);
        let mut out = tokio::io::BufWriter::new(writer);
        write_worker_message_async(&mut out, &hello).await.unwrap();
        let mut writer = out.into_inner();
        writer
            .write_all(b"{\"type\":\"hello\",\"type\":\"hello\"}\n{")
            .await
            .unwrap();
        drop(writer);
        let mut input = tokio::io::BufReader::with_capacity(3, reader);
        assert_eq!(
            read_worker_message_async(&mut input).await.unwrap(),
            Some(hello)
        );
        assert_eq!(
            read_worker_message_async::<_, WorkerHandshake>(&mut input)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_worker_message_async::<_, WorkerHandshake>(&mut input)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(read_worker_message_async::<_, WorkerHandshake>(&mut input)
            .await
            .unwrap()
            .is_none());
    }
}
