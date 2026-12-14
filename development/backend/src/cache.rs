use std::sync::Mutex;

use axum::body::Bytes;
use hashlink::LinkedHashMap;

use crate::model::VideoPart;

pub struct ResultCache {
    capacity: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    entries: LinkedHashMap<VideoPart, (Bytes, usize)>,
    used: usize,
    revision: u64,
}

impl ResultCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::new(State::default()),
        }
    }

    pub fn get(&self, part: &VideoPart) -> (Option<Bytes>, u64) {
        let mut state = self.state.lock().expect("result cache lock");
        let data = state.entries.to_back(part).map(|(data, _)| data.clone());
        (data, state.revision)
    }

    pub fn insert_if_current(&self, part: VideoPart, body: Bytes, revision: u64) {
        let mut state = self.state.lock().expect("result cache lock");
        if revision == state.revision {
            self.insert(&mut state, part, body);
        }
    }

    pub fn invalidate(&self, part: &VideoPart) {
        let mut state = self.state.lock().expect("result cache lock");
        state.revision = state.revision.wrapping_add(1);
        state.remove(part);
    }

    pub fn invalidate_video(&self, video_id: &str) {
        let mut state = self.state.lock().expect("result cache lock");
        state.revision = state.revision.wrapping_add(1);
        let mut removed = 0;
        state.entries.retain_with_order(|part, (_, weight)| {
            if part.video_id == video_id {
                removed += *weight;
                false
            } else {
                true
            }
        });
        state.used -= removed;
    }

    pub fn clear(&self) {
        let mut state = self.state.lock().expect("result cache lock");
        state.revision = state.revision.wrapping_add(1);
        state.entries.clear();
        state.used = 0;
    }

    pub fn publish(&self, part: VideoPart, body: Bytes) {
        let mut state = self.state.lock().expect("result cache lock");
        state.revision = state.revision.wrapping_add(1);
        self.insert(&mut state, part, body);
    }

    fn insert(&self, state: &mut State, part: VideoPart, body: Bytes) {
        state.remove(&part);
        // Include the key allocations and reserve space for each map entry and its bookkeeping.
        let weight = body.len() + part.video_id.capacity() + part.cid.capacity() + 192;
        if weight > self.capacity {
            return;
        }
        while state.used > self.capacity - weight {
            let (_, (_, evicted)) = state.entries.pop_front().expect("cache weight is tracked");
            state.used -= evicted;
        }
        state.entries.insert(part, (body, weight));
        state.used += weight;
    }
}

impl State {
    fn remove(&mut self, part: &VideoPart) {
        if let Some((_, weight)) = self.entries.remove(part) {
            self.used -= weight;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segments::EMPTY;

    fn part(cid: &str) -> VideoPart {
        VideoPart {
            video_id: "BV111cFeKEgY".into(),
            cid: cid.into(),
        }
    }

    #[test]
    fn evicts_the_least_recently_used_response() {
        let cache = ResultCache::new(440);
        cache.publish(part("1"), EMPTY);
        cache.publish(part("2"), EMPTY);
        assert!(cache.get(&part("1")).0.is_some());
        cache.publish(part("3"), EMPTY);
        assert!(cache.get(&part("1")).0.is_some());
        assert!(cache.get(&part("2")).0.is_none());
        assert!(cache.get(&part("3")).0.is_some());
    }

    #[test]
    fn invalidation_prevents_a_read_from_refilling_stale_results() {
        let cache = ResultCache::new(440);
        let key = part("1");
        let (_, revision) = cache.get(&key);
        cache.invalidate(&key);
        cache.insert_if_current(key.clone(), EMPTY, revision);
        assert!(cache.get(&key).0.is_none());
    }
}
