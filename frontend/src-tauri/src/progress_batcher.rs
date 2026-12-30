use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

/// Sends what changed about transfers (progress, state, finished, failed) to the page as one message, at most every
/// 100 ms. The first change after a quiet spell goes out at once. Only the newest state of each transfer is kept, so
/// its last one always arrives.
pub struct ProgressBatcher {
    /// Keyed by transfer ID — latest update wins, older intermediate frames are discarded.
    /// This is intentional: the UI only needs the most recent progress snapshot per transfer.
    pending: Arc<Mutex<HashMap<String, Value>>>,
    /// Wakes the emit loop when an update arrives while nothing is pending.
    wake: Arc<tokio::sync::Notify>,
}

/// Shortest time between two batches.
const BATCH_INTERVAL: Duration = Duration::from_millis(100);

impl ProgressBatcher {
    pub fn new() -> Self {
        Self {
            pending: Arc::new(Mutex::new(HashMap::new())),
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Push a progress update for a transfer ID. If an update for the same ID is
    /// already pending, it is replaced — only the latest state is sent to the UI.
    pub fn push(&self, transfer_id: String, update: Value) {
        let mut pending = self.pending.lock().unwrap();
        if pending.insert(transfer_id, update).is_none() && pending.len() == 1 {
            // notify_one keeps a permit when the loop is not waiting yet, so no wake-up is lost.
            self.wake.notify_one();
        }
    }

    /// Takes back the pending update of one transfer.
    pub fn flush_item(&self, transfer_id: &str) -> Option<Value> {
        let mut pending = self.pending.lock().unwrap();
        pending.remove(transfer_id)
    }

    /// Returns the number of pending progress updates currently queued.
    #[allow(dead_code)]
    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap().len()
    }

    /// Spawn the emit loop. Must be called once after `AppHandle` is available.
    /// The loop runs for the lifetime of the application.
    pub fn start_ticker(self: Arc<Self>, app_handle: AppHandle) {
        tauri::async_runtime::spawn(self.run(move |batch| {
            // Ignore errors: if the window is closed/reloading the emit fails silently, which is correct.
            let _ = app_handle.emit("desktop:transfer-progress-batch", &batch);
        }));
    }

    /// Emits the pending updates as one batch as soon as there are any, then at most once per `BATCH_INTERVAL`.
    pub async fn run(self: Arc<Self>, emit: impl Fn(Vec<Value>)) {
        loop {
            // PERF: Lock, drain into a local Vec, then DROP the lock before emitting, so push() callers are never
            // stalled by a slow emit.
            let batch: Vec<Value> = self.pending.lock().unwrap().drain().map(|(_, v)| v).collect();
            if batch.is_empty() {
                self.wake.notified().await;
                continue;
            }
            emit(batch);
            tokio::time::sleep(BATCH_INTERVAL).await;
        }
    }
}

impl Default for ProgressBatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_push_and_flush_item_clears_pending_progress() {
        let batcher = ProgressBatcher::new();
        assert_eq!(batcher.pending_count(), 0);

        batcher.push("tx-1".to_string(), serde_json::json!({ "id": "tx-1", "done": 100 }));
        batcher.push("tx-2".to_string(), serde_json::json!({ "id": "tx-2", "done": 200 }));
        assert_eq!(batcher.pending_count(), 2);

        // Flushing tx-1 removes its pending frame and returns it
        let flushed = batcher.flush_item("tx-1");
        assert!(flushed.is_some());
        assert_eq!(flushed.unwrap()["done"], 100);
        assert_eq!(batcher.pending_count(), 1);

        // Second flush for tx-1 returns None
        assert!(batcher.flush_item("tx-1").is_none());
        assert_eq!(batcher.pending_count(), 1);

        // tx-2 still remains in pending
        let flushed_tx2 = batcher.flush_item("tx-2");
        assert!(flushed_tx2.is_some());
        assert_eq!(flushed_tx2.unwrap()["done"], 200);
        assert_eq!(batcher.pending_count(), 0);
    }

    /// The first update after a quiet spell is emitted at once; the next batch waits for the interval.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_update_after_a_quiet_spell_is_emitted_at_once_then_batches_are_spaced() {
        let batcher = Arc::new(ProgressBatcher::new());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(Arc::clone(&batcher).run(move |batch| {
            let _ = tx.send((std::time::Instant::now(), batch.len()));
        }));
        let mut fastest = Duration::MAX;
        for round in 0..3 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let pushed = std::time::Instant::now();
            batcher.push(format!("tx-{round}"), serde_json::json!({ "id": round }));
            let (at, len) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            assert_eq!(len, 1);
            fastest = fastest.min(at - pushed);
            // Pushed right after a batch went out: held back until the interval has passed.
            batcher.push("next".into(), serde_json::json!({ "id": "next" }));
            let (next_at, _) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            assert!(next_at - at >= BATCH_INTERVAL - Duration::from_millis(5), "{:?}", next_at - at);
        }
        // The old free-running 50 ms ticker took 25 ms on average and up to 50 ms.
        assert!(fastest < Duration::from_millis(20), "first update took {fastest:?}");
    }

    #[test]
    fn test_push_overwrites_intermediate_progress() {
        let batcher = ProgressBatcher::new();
        batcher.push("tx-1".to_string(), serde_json::json!({ "id": "tx-1", "done": 100 }));
        batcher.push("tx-1".to_string(), serde_json::json!({ "id": "tx-1", "done": 500 }));
        assert_eq!(batcher.pending_count(), 1);

        let flushed = batcher.flush_item("tx-1").unwrap();
        assert_eq!(flushed["done"], 500);
    }
}
