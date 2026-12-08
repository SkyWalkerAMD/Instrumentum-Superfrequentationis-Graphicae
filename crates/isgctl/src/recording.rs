use crate::args::View;
use crate::client::{Error, Session};
use crate::offline::StagedFile;
use crate::output;
use clap::ValueEnum;
use isg_protocol::{
    EmptyParams, RecordPage, RecordReadParams, RecordStatus, RecordingLine, ReplayControl,
};
use isg_telemetry_bus::{
    export_json, export_prometheus, Replay, MAX_RECORD_BYTES, MAX_RECORD_PAGE,
};
use serde::Serialize;
use serde_json::json;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct Download {
    pub recording_id: Option<u64>,
    pub path: PathBuf,
}

pub(crate) async fn download(
    socket: &Path,
    options: Download,
    as_json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let mut staged = StagedFile::private(&options.path).map_err(Error::Output)?;
    let mut session = Session::connect(socket).await?;
    let stopped = if options.recording_id.is_none() {
        let status: RecordStatus = session.request("record-stop", EmptyParams {}).await?;
        if status.active || status.recording_id == 0 || status.bytes > MAX_RECORD_BYTES {
            return Err(Error::Protocol(
                "expected a stopped recording with a valid ID and size".into(),
            ));
        }
        Some(status)
    } else {
        None
    };
    let id = options
        .recording_id
        .or_else(|| stopped.as_ref().map(|s| s.recording_id))
        .ok_or_else(|| Error::Input("missing recording ID".into()))?;
    let mut offset = 0;
    loop {
        let page: RecordPage = session
            .request(
                "record-read",
                RecordReadParams {
                    recording_id: id,
                    offset,
                    limit: MAX_RECORD_PAGE,
                },
            )
            .await?;
        if !valid_page(&page, id, offset) {
            return Err(Error::Protocol(
                "invalid recording page identity, offset or length".into(),
            ));
        }
        staged
            .file()
            .map_err(Error::Output)?
            .write_all(&page.data)
            .map_err(Error::Output)?;
        offset = page.next_offset;
        if page.eof {
            break;
        }
    }
    if stopped.as_ref().is_some_and(|s| s.bytes != offset) {
        return Err(Error::Protocol(
            "download size differs from the stopped recording".into(),
        ));
    }
    // Validate the complete recording before exposing it under the requested name.
    if offset > 0 {
        Replay::open(staged.path())
            .map_err(|e| Error::Protocol(format!("invalid downloaded recording: {e}")))?;
    }
    staged.commit().map_err(Error::Output)?;
    let receipt = match stopped {
        Some(status) => serde_json::to_value(status).map_err(|e| Error::Protocol(e.to_string()))?,
        None => json!({"recording_id":id,"bytes":offset}),
    };
    output::result(out, &receipt, View::Fields, as_json).map_err(Error::Output)?;
    Ok(true)
}

fn valid_page(page: &RecordPage, id: u64, offset: u64) -> bool {
    page.recording_id == id
        && page.data.len() <= usize::from(MAX_RECORD_PAGE)
        && page.next_offset <= MAX_RECORD_BYTES
        && offset.checked_add(page.data.len() as u64) == Some(page.next_offset)
        && (page.eof || !page.data.is_empty())
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Export {
    Json,
    Prometheus,
}

pub struct ReplayOptions {
    pub path: PathBuf,
    pub position: Option<u64>,
    pub export: Option<Export>,
}

#[derive(Serialize)]
struct Timeline<'a> {
    version: u32,
    duration_ns: u64,
    entry_count: usize,
    entries: &'a [RecordingLine],
}

pub(crate) fn replay(
    options: ReplayOptions,
    as_json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let timeline = Replay::open(&options.path).map_err(|e| Error::Input(e.to_string()))?;
    let duration_ns = timeline.duration_ns();
    let at = options.position.unwrap_or(duration_ns).min(duration_ns);
    if let Some(format) = options.export {
        let frame = timeline
            .frame_at(at)
            .ok_or_else(|| Error::Input("no telemetry frame at this position".into()))?;
        match format {
            Export::Json => {
                let content = export_json(&frame).map_err(|e| Error::Protocol(e.to_string()))?;
                writeln!(out, "{content}").map_err(Error::Output)?;
            }
            Export::Prometheus => {
                let content = export_prometheus(&frame);
                if as_json {
                    output::json_line(out, &json!({"format":"prometheus","metrics":content}))
                        .map_err(Error::Output)?;
                } else {
                    out.write_all(content.as_bytes()).map_err(Error::Output)?;
                }
            }
        }
    } else if options.position.is_some() {
        let value = json!({
            "version": 1, "duration_ns": duration_ns, "entry_count": timeline.entries().len(),
            "control": ReplayControl { position_ns: at, paused: true },
            "event": timeline.seek(at), "frame": timeline.frame_at(at),
        });
        output::result(out, &value, View::Fields, as_json).map_err(Error::Output)?;
    } else if as_json {
        // Serialize by reference so a long recording is not cloned into a second JSON tree.
        let result = Timeline {
            version: 1,
            duration_ns,
            entry_count: timeline.entries().len(),
            entries: timeline.entries(),
        };
        serde_json::to_writer(&mut *out, &result)
            .map_err(|e| Error::Output(io::Error::other(e)))?;
        writeln!(out).map_err(Error::Output)?;
    } else {
        writeln!(
            out,
            "{} events, {} ns",
            timeline.entries().len(),
            duration_ns
        )
        .map_err(Error::Output)?;
        for entry in timeline.entries() {
            let value = serde_json::to_value(entry).map_err(|e| Error::Protocol(e.to_string()))?;
            output::result(out, &value, View::Fields, false).map_err(Error::Output)?;
        }
    }
    out.flush().map_err(Error::Output)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_rejects_wrong_ids_rewinds_empty_intermediate_pages_and_size_overflow() {
        let mut p = RecordPage {
            recording_id: 7,
            next_offset: 4,
            data: vec![1, 2],
            eof: true,
        };
        assert!(valid_page(&p, 7, 2));
        assert!(!valid_page(&p, 6, 2));
        assert!(!valid_page(&p, 7, 3));
        p.data.clear();
        p.eof = false;
        assert!(!valid_page(&p, 7, 4));
        p.eof = true;
        assert!(valid_page(&p, 7, 4));
        p.next_offset = MAX_RECORD_BYTES + 1;
        assert!(!valid_page(&p, 7, p.next_offset));
    }
}
