use crate::client::{next_frame, Error};
use crate::output::clean;
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::Print;
use crossterm::terminal::{
    self, Clear, ClearType, DisableLineWrap, EnableLineWrap, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use crossterm::{execute, queue};
use isg_protocol::{Sample, SampleStatus, TelemetryFrame, TimeBasis};
use std::io::{self, IsTerminal, Write};
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::signal::unix::{signal, SignalKind};

struct Monitor<'a, W: Write> {
    out: &'a mut W,
    raw: bool,
    size: (u16, u16),
    top: usize,
    device: &'a str,
    frame: Option<TelemetryFrame>,
}

impl<'a, W: Write> Monitor<'a, W> {
    fn enter(out: &'a mut W, device: &'a str) -> io::Result<Self> {
        let raw = io::stdin().is_terminal();
        if raw {
            terminal::enable_raw_mode()?;
        }
        let mut monitor = Self {
            out,
            raw,
            size: terminal::size().unwrap_or((80, 24)),
            top: 0,
            device,
            frame: None,
        };
        execute!(monitor.out, EnterAlternateScreen, Hide, DisableLineWrap)?;
        monitor.draw()?;
        Ok(monitor)
    }

    fn page_size(&self) -> usize {
        self.size.1.saturating_sub(4) as usize
    }

    fn line(out: &mut W, width: u16, y: u16, text: &str) -> io::Result<()> {
        let clipped: String = text.chars().take(width as usize).collect();
        queue!(out, MoveTo(0, y), Print(clipped))
    }

    fn draw(&mut self) -> io::Result<()> {
        let (width, height) = self.size;
        let page = self.page_size();
        let total = self.frame.as_ref().map_or(0, |f| f.samples.len());
        self.top = self.top.min(total.saturating_sub(page.max(1)));
        queue!(self.out, MoveTo(0, 0), Clear(ClearType::All))?;
        if height > 0 {
            Self::line(
                self.out,
                width,
                0,
                &format!("ISG telemetry   {}", self.device),
            )?;
        }
        if height > 1 {
            let status = match &self.frame {
                Some(f) => format!(
                    "Frame {}   epoch {}   daemon time {:.3} s   {} samples",
                    f.frame_seq,
                    f.bus_epoch,
                    f.published_at_mono_ns as f64 / 1e9,
                    total
                ),
                None => "Waiting for the first telemetry frame".to_owned(),
            };
            Self::line(self.out, width, 1, &status)?;
        }
        if height > 3 {
            Self::line(
                self.out,
                width,
                2,
                "READING         FRESHNESS   LAST READ        METRIC / CHANNEL / DEVICE / PROVIDER",
            )?;
            if let Some(f) = &self.frame {
                for (i, s) in f.samples.iter().skip(self.top).take(page).enumerate() {
                    Self::line(self.out, width, 3 + i as u16, &sample_line(s, f))?;
                }
            }
        }
        if height > 2 {
            let first = if total == 0 || page == 0 {
                0
            } else {
                self.top + 1
            };
            let controls = if self.raw {
                "q/Esc exit   Up/Down/PgUp/PgDn scroll"
            } else {
                "Ctrl+C exits"
            };
            Self::line(
                self.out,
                width,
                height - 1,
                &format!(
                    "{controls}   {first}-{} of {total}",
                    (self.top + page).min(total)
                ),
            )?;
        }
        self.out.flush()
    }

    // Only run nonblocking input polls while interactive. The pending socket read remains pinned.
    fn controls(&mut self) -> io::Result<bool> {
        let old = (self.top, self.size);
        if let Ok(size) = terminal::size() {
            self.size = size;
        }
        if self.raw {
            for _ in 0..16 {
                if !event::poll(Duration::ZERO)? {
                    break;
                }
                let Event::Key(key) = event::read()? else {
                    continue;
                };
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q' | 'Q') | KeyCode::Esc => return Ok(true),
                    KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(true)
                    }
                    KeyCode::Up => self.top = self.top.saturating_sub(1),
                    KeyCode::Down => self.top = self.top.saturating_add(1),
                    KeyCode::PageUp => self.top = self.top.saturating_sub(self.page_size().max(1)),
                    KeyCode::PageDown => {
                        self.top = self.top.saturating_add(self.page_size().max(1))
                    }
                    KeyCode::Home => self.top = 0,
                    KeyCode::End => self.top = self.frame.as_ref().map_or(0, |f| f.samples.len()),
                    _ => {}
                }
            }
        }
        if old != (self.top, self.size) {
            self.draw()?;
        }
        Ok(false)
    }
}

impl<W: Write> Drop for Monitor<'_, W> {
    fn drop(&mut self) {
        let _ = execute!(self.out, EnableLineWrap, LeaveAlternateScreen, Show);
        if self.raw {
            let _ = terminal::disable_raw_mode();
        }
    }
}

fn sample_line(sample: &Sample, frame: &TelemetryFrame) -> String {
    let reading = match sample.value {
        Some(v) => format!("{} {}", v, clean(&sample.key.unit)),
        None => "unavailable".to_owned(),
    };
    let fresh = !sample.stale
        && matches!(sample.last_status, SampleStatus::Ok | SampleStatus::Pending)
        && sample.bus_epoch == frame.bus_epoch
        && sample.sample_seq.is_some()
        && sample.time_basis != TimeBasis::Unknown
        && sample
            .collected_at_mono_ns
            .and_then(|t| frame.published_at_mono_ns.checked_sub(t))
            .is_some_and(|age| age < sample.ttl_ns);
    let freshness = if sample.value.is_none() {
        "missing"
    } else if fresh {
        "fresh"
    } else {
        "stale"
    };
    let last_read = match sample.last_status {
        SampleStatus::Ok => "ok",
        SampleStatus::Pending => "pending",
        SampleStatus::Timeout => "timeout",
        SampleStatus::Unavailable => "unavailable",
        SampleStatus::Unsupported => "unsupported",
        SampleStatus::PermissionDenied => "denied",
        SampleStatus::UnknownTime => "unknown time",
    };
    format!(
        "{reading:<15} {freshness:<11} {last_read:<16} {} / {} / {} / {}",
        clean(&sample.key.metric),
        clean(&sample.key.channel_id),
        clean(&sample.key.device_id),
        clean(&sample.key.provider)
    )
}

pub async fn watch(
    out: &mut impl Write,
    stream: &mut (impl AsyncRead + Unpin),
    device: &str,
    wait: Duration,
    count: Option<u64>,
) -> Result<bool, Error> {
    // Install all termination handlers before changing any terminal state.
    let mut interrupt = signal(SignalKind::interrupt()).map_err(Error::Output)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(Error::Output)?;
    let mut quit = signal(SignalKind::quit()).map_err(Error::Output)?;
    let mut hangup = signal(SignalKind::hangup()).map_err(Error::Output)?;
    let mut monitor = Monitor::enter(out, device).map_err(Error::Output)?;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut seen = 0;
    while count.is_none_or(|limit| seen < limit) {
        let next = next_frame(stream, wait);
        tokio::pin!(next);
        loop {
            tokio::select! {
                _ = interrupt.recv() => return Ok(true),
                _ = terminate.recv() => return Ok(true),
                _ = quit.recv() => return Ok(true),
                _ = hangup.recv() => return Ok(true),
                _ = tick.tick() => {
                    if monitor.controls().map_err(Error::Output)? { return Ok(true); }
                }
                result = &mut next => {
                    monitor.frame = Some(result?.1);
                    monitor.draw().map_err(Error::Output)?;
                    seen += 1;
                    break;
                }
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::StreamKey;

    #[test]
    fn displayed_freshness_obeys_the_daemon_clock_and_distinguishes_missing_from_zero() {
        let mut sample = Sample {
            key: StreamKey {
                provider: "sim".into(),
                device_id: "gpu".into(),
                channel_id: "fan0".into(),
                metric: "speed".into(),
                unit: "rpm".into(),
            },
            bus_epoch: 2,
            provider_epoch: "sim1".into(),
            sample_seq: Some(4),
            value: Some(0.0),
            collected_at_mono_ns: Some(100),
            time_basis: TimeBasis::DirectRead,
            last_attempt_mono_ns: Some(100),
            last_status: SampleStatus::Pending,
            ttl_ns: 10,
            stale: false,
        };
        let mut frame = TelemetryFrame {
            bus_epoch: 2,
            frame_seq: 4,
            published_at_mono_ns: 109,
            samples: vec![],
        };
        assert!(sample_line(&sample, &frame).contains("fresh"));
        assert!(sample_line(&sample, &frame).starts_with("0 rpm"));
        frame.published_at_mono_ns = 110;
        assert!(sample_line(&sample, &frame).contains("stale"));
        frame.published_at_mono_ns = 109;
        sample.last_status = SampleStatus::Timeout;
        assert!(sample_line(&sample, &frame).contains("stale"));
        sample.value = None;
        let absent = sample_line(&sample, &frame);
        assert!(absent.starts_with("unavailable") && absent.contains("missing"));
    }
}
