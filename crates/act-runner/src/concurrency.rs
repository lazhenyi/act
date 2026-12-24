//! Process-local coordination for job `concurrency` groups.
//!
//! Groups serialize jobs within one runner process. Separate `act` processes
//! do not share state; cross-process coordination would require a persistent
//! lease store and is intentionally outside this module.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;

/// Coordinates named concurrency groups for one runner.
#[derive(Debug, Default)]
pub(crate) struct ConcurrencyCoordinator {
    groups: Mutex<BTreeMap<String, Arc<Group>>>,
    next_id: AtomicU64,
}

#[derive(Debug, Default)]
struct Group {
    gate: Arc<AsyncMutex<()>>,
    active: Mutex<Option<(u64, CancellationToken)>>,
}

/// Held while a job owns a concurrency group.
#[derive(Debug)]
pub(crate) struct ConcurrencyGuard {
    group: Arc<Group>,
    id: u64,
    _gate: OwnedMutexGuard<()>,
}

impl Drop for ConcurrencyGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.group.active.lock()
            && active.as_ref().is_some_and(|(id, _)| *id == self.id)
        {
            *active = None;
        }
    }
}

impl ConcurrencyCoordinator {
    /// Waits for `group`, optionally cancelling the job currently holding it.
    ///
    /// Returns `None` when `cancellation` fires while waiting. The returned
    /// guard releases the group on drop, including after job cleanup.
    pub(crate) async fn acquire(
        &self,
        group: String,
        cancel_in_progress: bool,
        cancellation: &CancellationToken,
    ) -> Option<ConcurrencyGuard> {
        let state = {
            let mut groups = self.groups.lock().ok()?;
            Arc::clone(
                groups
                    .entry(group)
                    .or_insert_with(|| Arc::new(Group::default())),
            )
        };
        if cancel_in_progress
            && let Ok(active) = state.active.lock()
            && let Some((_, token)) = active.as_ref()
        {
            token.cancel();
        }
        let gate = tokio::select! {
            biased;
            () = cancellation.cancelled() => return None,
            gate = Arc::clone(&state.gate).lock_owned() => gate,
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut active) = state.active.lock() {
            *active = Some((id, cancellation.clone()));
        }
        Some(ConcurrencyGuard {
            group: state,
            id,
            _gate: gate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn same_group_serializes_and_cancel_in_progress_cancels_holder() {
        let coordinator = Arc::new(ConcurrencyCoordinator::default());
        let first_token = CancellationToken::new();
        let first = coordinator
            .acquire("deploy".to_owned(), false, &first_token)
            .await
            .expect("first");
        let second_coordinator = Arc::clone(&coordinator);
        let second_token = CancellationToken::new();
        let second_token_wait = second_token.clone();
        let waiting = tokio::spawn(async move {
            second_coordinator
                .acquire("deploy".to_owned(), true, &second_token_wait)
                .await
        });
        tokio::task::yield_now().await;
        assert!(first_token.is_cancelled());
        assert!(!waiting.is_finished());
        drop(first);
        let second = waiting.await.expect("join").expect("acquired");
        drop(second);

        let holder = CancellationToken::new();
        let guard = coordinator
            .acquire("other".to_owned(), false, &holder)
            .await
            .expect("holder");
        let waiter_token = CancellationToken::new();
        waiter_token.cancel();
        assert!(
            coordinator
                .acquire("other".to_owned(), false, &waiter_token)
                .await
                .is_none()
        );
        drop(guard);
    }
}
