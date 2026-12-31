//! The worker samples the driver's plain stage lines. Only counts and
//! launcher-owned labels may cross into AppKit. Never display a raw step,
//! summary or diagnostic, which may contain paths or game data.
use std::{
    fs::File,
    os::unix::fs::FileExt,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Input,
    Tools,
    Building(Option<Step>),
    Verifying,
    Opening,
    Stopping,
}

impl Phase {
    pub(super) fn cancellable(self) -> bool {
        matches!(self, Self::Input | Self::Tools | Self::Building(_))
    }

    pub(super) fn message(self, seconds: u64) -> String {
        let time = elapsed(seconds);
        let label = match self {
            Self::Input => "Checking build input",
            Self::Tools => "Verifying build tools",
            Self::Building(None) => "Building for this Mac",
            Self::Building(Some(step)) => {
                let mut text = format!(
                    "{}…  ·  {time} elapsed\nStage {} of {}",
                    step.label, step.current, step.total
                );
                if let Some(pct) = step.percent {
                    let qualifier = if step.estimated { "About " } else { "" };
                    text.push_str(&format!("  ·  {qualifier}{pct}% of this step"));
                }
                return text;
            }
            Self::Verifying => "Verifying app signature",
            Self::Opening => "Asking macOS to open the app",
            Self::Stopping => "Stopping build",
        };
        format!("{label}…  ·  {time} elapsed")
    }
}

pub(super) fn elapsed(seconds: u64) -> String {
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    if minutes < 60 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{}:{:02}:{seconds:02}", minutes / 60, minutes % 60)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Step {
    current: u16,
    total: u16,
    label: &'static str,
    percent: Option<u8>,
    estimated: bool,
}

fn label(head: &str) -> &'static str {
    let (name, step) = head.split_once(" · ").unwrap_or((head, ""));
    match name {
        "build ID lookup" => "Identifying the build",
        "rewrite" => "Preparing game modules",
        "shader split" => "Collecting shaders",
        "Mac shaders" if step == "cache check" => "Checking the shader cache",
        "Mac shaders" if step == "compiling" => "Compiling Metal shaders",
        "Mac shaders" | "GL shaders" | "Vulkan shaders" => "Preparing Metal shaders",
        "Pipeline prebuild" => "Precompiling Metal pipelines",
        "Pipeline archive" => "Building the Metal pipeline archive",
        "stage external DLC" => "Preparing add-ons",
        "heap check" | "address regions" => "Checking memory requirements",
        "UE shader decode" | "GLSLC capture" => "Preparing shaders",
        "Mac host" => "Preparing the Mac runtime",
        "Mac app" if step == "signing" => "Signing the Mac app",
        "Mac app" => "Assembling the Mac app",
        _ if name.starts_with("unpack ") => "Unpacking game files",
        _ if name.starts_with("pack ") => "Packing game files",
        _ if name.starts_with("check ") || name.starts_with("survey: ") => "Checking game files",
        _ => "Building for this Mac",
    }
}

// packer/src/driver_progress.rs emits starts, step changes, periodic counts
// and stage ends. Plans can grow or restart. A percentage describes just
// the current step and is never a completion or launch signal.
enum Record {
    Active(Step),
    End,
}

fn record(line: &[u8]) -> Option<Record> {
    let (stamp, rest) = line.split_at_checked(11)?;
    if !stamp.iter().zip(b"[00:00:00] ").all(|(&value, &pattern)| {
        if pattern == b'0' {
            value.is_ascii_digit()
        } else {
            value == pattern
        }
    }) {
        return None;
    }
    let rest = str::from_utf8(rest).ok()?;
    let end = ["✓ ", "✗ ", "⚠ "]
        .into_iter()
        .find_map(|mark| rest.strip_prefix(mark));
    let (position, detail) = end.unwrap_or(rest).strip_prefix('[')?.split_once("] ")?;
    let (current, total) = position.split_once('/')?;
    let current = current.parse::<u16>().ok()?;
    let total = total.parse::<u16>().ok()?;
    if current == 0 || current > total {
        return None;
    }
    if end.is_some() {
        return Some(Record::End);
    }
    let (head, counts) = if let Some(head) = detail.strip_suffix(" …") {
        (head, "")
    } else {
        detail.rsplit_once(": ")?
    };
    let percent = counts
        .split_once("%, ")
        .and_then(|(value, _)| value.parse::<u8>().ok())
        .filter(|&value| value < 100);
    Some(Record::Active(Step {
        current,
        total,
        label: label(head),
        percent,
        estimated: counts.contains("/~"),
    }))
}

#[derive(Default)]
pub(super) struct BuildLog {
    offset: u64,
    observed: u64,
    latest: Option<(Instant, Step)>,
}

impl BuildLog {
    // Positional reads on the original file never move the child's shared
    // stdout/stderr offset. Ignore a clipped first line and retry a partial
    // final one on the next sample. Log I/O must never fail a build.
    pub(super) fn sample(&mut self, file: &File, now: Instant) -> Option<Step> {
        let size = file.metadata().ok()?.len();
        if size < self.observed {
            *self = Self::default();
        }
        if size > self.observed {
            let mut bytes = [0; 16384];
            let start = self.offset.max(size.saturating_sub(bytes.len() as u64));
            let data = &mut bytes[..(size - start) as usize];
            file.read_exact_at(data, start).ok()?;
            self.observed = size;
            if start != self.offset {
                self.latest = None;
            }
            let mut cursor = start;
            for line in data.split_inclusive(|&b| b == b'\n') {
                let Some(line) = line.strip_suffix(b"\n") else {
                    break;
                };
                if cursor == self.offset
                    && let Some(event) = record(line)
                {
                    self.latest = match event {
                        Record::Active(step) => Some((now, step)),
                        Record::End => None,
                    };
                }
                cursor += line.len() as u64 + 1;
                self.offset = cursor;
            }
        }
        // The driver normally reports every 30s. If two beats go missing,
        // fall back to elapsed time rather than keeping a stale step.
        self.latest
            .filter(|(seen, _)| now.saturating_duration_since(*seen) < Duration::from_secs(75))
            .map(|(_, step)| step)
    }
}
