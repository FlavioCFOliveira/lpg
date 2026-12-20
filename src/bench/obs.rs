//! The metrics sink path (TS-24; rmp #122): lpg's recording sink, which
//! the laboratory's counter workload called through `&dyn MetricsSink`.

use std::sync::Arc;

use crate::obs::MetricsSink;
use crate::obs::recording::RecordingSink;

/// lpg's recording sink: every call under one mutex.
#[derive(Debug, Default, Clone)]
pub struct Recording(Arc<RecordingSink>);

impl Recording {
    /// An empty sink.
    #[must_use]
    pub fn new() -> Recording {
        Recording::default()
    }

    /// The sink, to pass where lpg takes one.
    #[must_use]
    pub fn sink(&self) -> Arc<dyn MetricsSink> {
        self.0.clone()
    }

    /// The value of counter `name`.
    #[must_use]
    pub fn counter(&self, name: &str) -> u64 {
        self.0.snapshot().counter(name)
    }
}
