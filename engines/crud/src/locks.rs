use mcle_sdk::SandboxId;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};

type Name = (SandboxId, String);

/// One lock per record in use, shared by every engine of an instance.
#[derive(Default)]
pub(crate) struct RecordLocks {
    records: Mutex<HashMap<Name, Arc<Turn>>>,
}

#[derive(Default)]
struct Turn {
    holder: Mutex<Option<(ThreadId, usize)>>,
    freed: Condvar,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RecordLocks {
    pub(crate) fn lock(self: &Arc<Self>, sb: &SandboxId, key: String) -> RecordGuard {
        let name = (sb.clone(), key);
        let turn = held(&self.records).entry(name.clone()).or_default().clone();
        let me = thread::current().id();
        let mut holder = held(&turn.holder);
        while holder.is_some_and(|(id, _)| id != me) {
            holder = turn
                .freed
                .wait(holder)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *holder = Some((me, holder.map_or(1, |(_, depth)| depth + 1)));
        drop(holder);
        RecordGuard {
            locks: self.clone(),
            name,
            turn: Some(turn),
            _thread: PhantomData,
        }
    }
}

/// Not `Send`, so a future cannot hold one across an await.
pub struct RecordGuard {
    locks: Arc<RecordLocks>,
    name: Name,
    turn: Option<Arc<Turn>>,
    _thread: PhantomData<*const ()>,
}

impl Drop for RecordGuard {
    fn drop(&mut self) {
        let Some(turn) = self.turn.take() else {
            return;
        };
        {
            let mut holder = held(&turn.holder);
            *holder = holder.and_then(|(id, depth)| (depth > 1).then_some((id, depth - 1)));
            if holder.is_none() {
                turn.freed.notify_one();
            }
        }
        drop(turn);
        let mut records = held(&self.locks.records);
        // Only the map's own reference is left: nobody holds or waits for it.
        if records
            .get(&self.name)
            .is_some_and(|t| Arc::strong_count(t) == 1)
        {
            records.remove(&self.name);
        }
    }
}
