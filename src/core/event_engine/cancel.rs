//! Managed effects cancellation module.
//!
//! This module provides [`CancellationSource`] which is owned by a managed
//! effect, and [`CancellationTask`] which is used by the code executed by that
//! effect to find out when it should stop.

use async_channel::{Receiver, Sender};

/// Managed effect cancellation source.
///
/// Each managed effect has its own source, so cancellation of one effect can't
/// be received by another. Cancellation is permanent: tasks created or awaited
/// after [`CancellationSource::cancel`] complete immediately.
#[derive(Debug)]
pub(crate) struct CancellationSource {
    /// Channel which is closed to notify about cancellation.
    cancel_tx: Sender<()>,

    /// Receiver which is handed to the cancellation tasks.
    cancel_rx: Receiver<()>,
}

impl CancellationSource {
    pub fn new() -> Self {
        let (cancel_tx, cancel_rx) = async_channel::bounded(1);
        Self {
            cancel_tx,
            cancel_rx,
        }
    }

    /// Cancel all tasks created by this source.
    ///
    /// This call never blocks.
    pub fn cancel(&self) {
        self.cancel_tx.close();
    }

    /// Whether source has been cancelled or not.
    pub fn is_cancelled(&self) -> bool {
        self.cancel_tx.is_closed()
    }

    /// Create task which completes when this source is cancelled.
    pub fn task(&self) -> CancellationTask {
        CancellationTask {
            cancel_rx: self.cancel_rx.clone(),
        }
    }
}

/// Managed effect cancellation task.
#[derive(Clone, Debug)]
pub(crate) struct CancellationTask {
    cancel_rx: Receiver<()>,
}

impl CancellationTask {
    /// Wait until the source is cancelled (or dropped).
    pub async fn wait_for_cancel(&self) {
        // Nothing is ever sent, so `recv` completes only when channel is closed.
        while self.cancel_rx.recv().await.is_ok() {}
    }
}

#[cfg(test)]
mod should {
    use super::*;
    use futures::FutureExt;

    #[tokio::test]
    async fn wait_for_cancel() {
        let source = CancellationSource::new();
        let task = source.task();
        assert!(task.wait_for_cancel().now_or_never().is_none());

        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
            source.cancel();
        });

        task.wait_for_cancel().await;
    }

    #[test]
    fn complete_when_cancelled_before_wait() {
        let source = CancellationSource::new();
        let task = source.task();
        source.cancel();

        assert!(source.is_cancelled());
        assert!(task.wait_for_cancel().now_or_never().is_some());
        assert!(source.task().wait_for_cancel().now_or_never().is_some());
    }

    #[test]
    fn not_cancel_tasks_of_another_source() {
        let (source1, source2) = (CancellationSource::new(), CancellationSource::new());
        let (task1, task2) = (source1.task(), source2.task());
        source1.cancel();

        assert!(task2.wait_for_cancel().now_or_never().is_none());
        assert!(task1.wait_for_cancel().now_or_never().is_some());
        assert!(!source2.is_cancelled());
    }
}
