//! Combines paths that the operating system delivers one at a time.
//!
//! Finder, the Dock and some file managers send one "open file" event per item
//! even when two items were selected together. The collector buffers paths and
//! reports them as one batch once no new path has arrived for a short window.

use std::time::{Duration, Instant};

/// How long the collector waits for another path before it hands over a batch.
pub const DEFAULT_WINDOW: Duration = Duration::from_millis(400);

#[derive(Debug)]
pub struct PathCollector {
    window: Duration,
    paths: Vec<String>,
    last: Option<Instant>,
}

impl Default for PathCollector {
    fn default() -> Self {
        Self::new(DEFAULT_WINDOW)
    }
}

impl PathCollector {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            paths: Vec::new(),
            last: None,
        }
    }

    /// Add a path received at `now`. A path already in the batch is ignored.
    pub fn push(&mut self, path: String, now: Instant) {
        if !self.paths.contains(&path) {
            self.paths.push(path);
        }
        self.last = Some(now);
    }

    /// The batch, once the window has passed with no new path.
    pub fn take_ready(&mut self, now: Instant) -> Option<Vec<String>> {
        let last = self.last?;
        if now.duration_since(last) >= self.window {
            self.last = None;
            Some(std::mem::take(&mut self.paths))
        } else {
            None
        }
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_events_combine_into_one_batch() {
        let t0 = Instant::now();
        let mut c = PathCollector::new(Duration::from_millis(100));
        assert!(c.take_ready(t0).is_none());
        c.push("/a".into(), t0);
        c.push("/b".into(), t0 + Duration::from_millis(60));
        assert!(c.take_ready(t0 + Duration::from_millis(120)).is_none());
        let got = c.take_ready(t0 + Duration::from_millis(170)).unwrap();
        assert_eq!(got, vec!["/a", "/b"]);
        assert!(c.is_empty());
        assert!(c.take_ready(t0 + Duration::from_secs(5)).is_none());
    }

    #[test]
    fn duplicates_are_ignored() {
        let t0 = Instant::now();
        let mut c = PathCollector::new(Duration::from_millis(10));
        c.push("/a".into(), t0);
        c.push("/a".into(), t0);
        assert_eq!(
            c.take_ready(t0 + Duration::from_secs(1)).unwrap(),
            vec!["/a"]
        );
    }
}
