//! Bounded, pull-based diagnostics. Plugin callbacks never call application code or perform I/O.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::FailureKind;
use crate::plugin::PluginId;

/// Maximum retained records per buffer and per helper snapshot. A buffer also keeps at most
/// 64 KiB of their text between drains; a record past either bound counts in
/// [`DiagnosticBatch::dropped`].
pub const DIAGNOSTIC_CAPACITY: usize = 128;
/// Maximum UTF-8 bytes retained from one diagnostic message.
pub const DIAGNOSTIC_MESSAGE_BYTES: usize = 4096;

/// Severity reported by the plugin or host, including CLAP's two misbehavior categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagnosticSeverity {
    /// Low-level debugging information.
    Debug,
    /// Informational status.
    Info,
    /// Recoverable or suspicious condition.
    Warning,
    /// An operation failed.
    Error,
    /// The producer reported a fatal condition.
    Fatal,
    /// The plugin reported a host contract violation.
    HostMisbehaving,
    /// A plugin contract violation was reported.
    PluginMisbehaving,
}

/// One bounded diagnostic record with optional plugin and slot context.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Diagnostic {
    /// Severity reported by the producer.
    pub severity: DiagnosticSeverity,
    /// Human-readable UTF-8 text; not a stable machine-readable code.
    pub message: String,
    /// Present for messages from a plugin; helper failures can identify only the slot.
    pub plugin: Option<PluginId>,
    /// Zero-based plugin slot, when known.
    pub slot: Option<usize>,
    /// Present for host operation failures, absent for plugin-authored log messages.
    pub failure_kind: Option<FailureKind>,
    /// The original message exceeded the retained UTF-8 byte limit.
    pub truncated: bool,
}

impl Diagnostic {
    /// Each field as given.
    #[doc(hidden)]
    #[must_use]
    pub fn new(
        severity: DiagnosticSeverity,
        message: String,
        plugin: Option<PluginId>,
        slot: Option<usize>,
        failure_kind: Option<FailureKind>,
        truncated: bool,
    ) -> Diagnostic {
        Diagnostic {
            severity,
            message,
            plugin,
            slot,
            failure_kind,
            truncated,
        }
    }
}

/// Records drained since the last snapshot. Loss is explicit; this is not an audit log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
#[must_use]
pub struct DiagnosticBatch {
    /// Retained diagnostics in observed order.
    pub records: Vec<Diagnostic>,
    /// Records lost to capacity, concurrent access, or snapshot aggregation.
    pub dropped: u64,
}

impl DiagnosticBatch {
    /// Each field as given.
    #[doc(hidden)]
    pub fn new(records: Vec<Diagnostic>, dropped: u64) -> DiagnosticBatch {
        DiagnosticBatch { records, dropped }
    }

    /// Merges a snapshot while keeping the aggregate bounded, preserving earlier records.
    pub fn append(&mut self, mut other: Self) {
        let available = DIAGNOSTIC_CAPACITY.saturating_sub(self.records.len());
        let overflow = other.records.len().saturating_sub(available);
        self.dropped = self
            .dropped
            .saturating_add(other.dropped)
            .saturating_add(overflow as u64);
        other.records.truncate(available);
        self.records.extend(other.records);
    }
}

/// Bytes of message text a buffer holds until it is taken. A record whose text no longer fits is
/// dropped as lost.
pub(crate) const DIAGNOSTIC_TEXT_BYTES: usize = 64 * 1024;

/// A record's message, kept without allocating.
enum Message {
    /// The bytes at this range of the buffer's text.
    Text(std::ops::Range<usize>),
    /// Text made from a count as the record is taken.
    Count(fn(u64) -> String, u64),
}

struct Entry {
    severity: DiagnosticSeverity,
    message: Message,
    slot: Option<usize>,
    failure_kind: Option<FailureKind>,
    truncated: bool,
}

struct Records {
    entries: VecDeque<Entry>,
    text: String,
}

struct Buffer {
    records: Mutex<Records>,
    dropped: AtomicU64,
    /// The plugin every record of this buffer comes from.
    plugin: Option<PluginId>,
}

/// A clone shares storage. Insertion never waits for a reader, never invokes user code and never
/// allocates: its storage is set aside as the buffer is made, and a record's text is made, when
/// a producer gives a count, only as [`Self::take`] drains it.
#[derive(Clone)]
pub struct DiagnosticBuffer(Arc<Buffer>);

impl std::fmt::Debug for DiagnosticBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiagnosticBuffer")
            .field("plugin", &self.0.plugin)
            .finish_non_exhaustive()
    }
}

impl Default for DiagnosticBuffer {
    fn default() -> Self {
        DiagnosticBuffer::new(None)
    }
}

impl DiagnosticBuffer {
    /// A buffer whose records all come from `plugin`.
    #[must_use]
    pub fn for_plugin(plugin: PluginId) -> Self {
        DiagnosticBuffer::new(Some(plugin))
    }

    fn new(plugin: Option<PluginId>) -> Self {
        let buffer = DiagnosticBuffer(Arc::new(Buffer {
            records: Mutex::new(Records {
                entries: VecDeque::with_capacity(DIAGNOSTIC_CAPACITY),
                text: String::with_capacity(DIAGNOSTIC_TEXT_BYTES),
            }),
            dropped: AtomicU64::new(0),
            plugin,
        }));
        // Some platforms make the native mutex as it is first locked.
        drop(buffer.0.records.lock());
        buffer
    }

    /// Tries to append a bounded diagnostic; counts loss on contention or capacity exhaustion.
    pub fn record(
        &self,
        severity: DiagnosticSeverity,
        message: &str,
        slot: Option<usize>,
        failure_kind: Option<FailureKind>,
    ) {
        let mut end = message.len().min(DIAGNOSTIC_MESSAGE_BYTES);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        self.push(|records| {
            let start = records.text.len();
            if DIAGNOSTIC_TEXT_BYTES - start < end {
                return None;
            }
            records.text.push_str(&message[..end]);
            Some(Entry {
                severity,
                message: Message::Text(start..start + end),
                slot,
                failure_kind,
                truncated: end < message.len(),
            })
        });
    }

    /// As [`Self::record`], with the message `describe` makes of `count` as the record is taken.
    pub fn record_count(
        &self,
        severity: DiagnosticSeverity,
        describe: fn(u64) -> String,
        count: u64,
        slot: Option<usize>,
        failure_kind: Option<FailureKind>,
    ) {
        self.push(|_| {
            Some(Entry {
                severity,
                message: Message::Count(describe, count),
                slot,
                failure_kind,
                truncated: false,
            })
        });
    }

    fn push(&self, entry: impl FnOnce(&mut Records) -> Option<Entry>) {
        let Ok(mut records) = self.0.records.try_lock() else {
            self.0.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if records.entries.len() == DIAGNOSTIC_CAPACITY {
            self.0.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match entry(&mut records) {
            Some(entry) => records.entries.push_back(entry),
            None => {
                self.0.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Drains the queue, making the records' text. Call from application/control code, never an
    /// audio callback.
    pub fn take(&self) -> DiagnosticBatch {
        let mut records = self.0.records.lock().unwrap_or_else(|p| p.into_inner());
        let Records { entries, text } = &mut *records;
        let batch = DiagnosticBatch {
            records: entries
                .drain(..)
                .map(|entry| {
                    let (message, truncated) = match entry.message {
                        Message::Text(range) => (text[range].to_owned(), entry.truncated),
                        Message::Count(describe, count) => {
                            let mut message = describe(count);
                            let truncated = message.len() > DIAGNOSTIC_MESSAGE_BYTES;
                            let mut end = message.len().min(DIAGNOSTIC_MESSAGE_BYTES);
                            while !message.is_char_boundary(end) {
                                end -= 1;
                            }
                            message.truncate(end);
                            (message, truncated)
                        }
                    };
                    Diagnostic {
                        severity: entry.severity,
                        message,
                        plugin: self.0.plugin.clone(),
                        slot: entry.slot,
                        failure_kind: entry.failure_kind,
                        truncated,
                    }
                })
                .collect(),
            dropped: self.0.dropped.swap(0, Ordering::Relaxed),
        };
        text.clear();
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_records_and_text_and_reports_overflow_and_utf8_truncation() {
        let buffer = DiagnosticBuffer::default();
        for _ in 0..DIAGNOSTIC_CAPACITY + 3 {
            buffer.record(DiagnosticSeverity::Warning, "short", None, None);
        }
        let batch = buffer.take();
        assert_eq!(batch.records.len(), DIAGNOSTIC_CAPACITY);
        assert_eq!(batch.dropped, 3);
        assert_eq!(buffer.take(), DiagnosticBatch::default());

        // Each message is cut to its limit at a character boundary, and the text the buffer
        // holds bounds how many it keeps.
        let message = "한".repeat(DIAGNOSTIC_MESSAGE_BYTES);
        let kept =
            DIAGNOSTIC_TEXT_BYTES / (DIAGNOSTIC_MESSAGE_BYTES - DIAGNOSTIC_MESSAGE_BYTES % 3);
        for _ in 0..kept + 2 {
            buffer.record(DiagnosticSeverity::Warning, &message, None, None);
        }
        let batch = buffer.take();
        assert_eq!((batch.records.len(), batch.dropped), (kept, 2));
        assert!(
            batch
                .records
                .iter()
                .all(|r| r.truncated && r.message.len() <= DIAGNOSTIC_MESSAGE_BYTES)
        );
        // Taking frees the text for the next records.
        buffer.record(DiagnosticSeverity::Warning, &message, None, None);
        assert_eq!(buffer.take().records.len(), 1);
    }

    #[test]
    fn a_count_is_made_text_as_it_is_taken_with_the_buffer_s_plugin() {
        let plugin = PluginId::new(crate::PluginFormat::Clap, "id");
        let buffer = DiagnosticBuffer::for_plugin(plugin.clone());
        buffer.record_count(
            DiagnosticSeverity::Warning,
            |count| format!("{count} events"),
            3,
            Some(1),
            None,
        );
        let batch = buffer.take();
        assert_eq!(batch.records[0].message, "3 events");
        assert_eq!(batch.records[0].plugin, Some(plugin));
        assert_eq!(batch.records[0].slot, Some(1));
    }

    #[test]
    fn contention_drops_without_waiting_and_snapshot_merge_counts_loss() {
        let buffer = DiagnosticBuffer::default();
        let guard = buffer.0.records.lock().unwrap();
        buffer.record(DiagnosticSeverity::Info, "busy", None, None);
        drop(guard);
        assert_eq!(buffer.take().dropped, 1);
        for _ in 0..DIAGNOSTIC_CAPACITY {
            buffer.record(DiagnosticSeverity::Info, "retained", None, None);
        }
        let mut batch = buffer.take();
        batch.append(batch.clone());
        assert_eq!(batch.records.len(), DIAGNOSTIC_CAPACITY);
        assert_eq!(batch.dropped, DIAGNOSTIC_CAPACITY as u64);
    }
}
