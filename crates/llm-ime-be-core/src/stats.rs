use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::candidates::RankedCandidate;

pub const INPUT_LOG_MAX_LEN: usize = 100_000;

/// Fixed-capacity FIFO sample buffer: pushing past capacity overwrites the oldest entry.
/// Used by the per-offset input log so memory per offset stays bounded at `CAP` doubles.
#[derive(Debug, Clone)]
pub struct DoubleRingBuffer<const CAP: usize = 4096> {
    data: Vec<f64>,
    head: usize,
}

impl<const CAP: usize> Default for DoubleRingBuffer<CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CAP: usize> DoubleRingBuffer<CAP> {
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            head: 0,
        }
    }

    pub fn push(&mut self, value: f64) {
        if CAP == 0 {
            return;
        }
        if self.data.len() < CAP {
            self.data.push(value);
            return;
        }
        self.data[self.head] = value;
        self.head = (self.head + 1) % CAP;
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Returns the `i`-th oldest live sample (`0` is oldest, `len() - 1` is newest).
    pub fn get(&self, i: usize) -> Option<f64> {
        let len = self.data.len();
        if i >= len {
            return None;
        }
        Some(self.data[(self.head + i) % len])
    }

    pub fn to_vec(&self) -> Vec<f64> {
        let len = self.data.len();
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(self.data[(self.head + i) % len]);
        }
        out
    }

    pub fn iter(&self) -> DoubleRingIter<'_, CAP> {
        DoubleRingIter { buf: self, idx: 0 }
    }
}

pub struct DoubleRingIter<'a, const CAP: usize> {
    buf: &'a DoubleRingBuffer<CAP>,
    idx: usize,
}

impl<const CAP: usize> Iterator for DoubleRingIter<'_, CAP> {
    type Item = f64;

    fn next(&mut self) -> Option<Self::Item> {
        let val = self.buf.get(self.idx)?;
        self.idx += 1;
        Some(val)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.buf.len().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastCandidatesSnapshot {
    pub time: f64,
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputLogSnapshot {
    pub key_delta_times: Vec<f64>,
    pub last_key_time: Option<f64>,
    pub zi_delta_times: Vec<f64>,
    pub last_zi_time: Option<f64>,
    pub zi_count: u64,
    pub last_candidates: LastCandidatesSnapshot,
    pub offset_times: BTreeMap<String, Vec<f64>>,
}

#[derive(Debug, Clone)]
pub(crate) struct InputStats {
    key_delta_times: Vec<f64>,
    zi_delta_times: Vec<f64>,
    last_key_time_ms: Option<f64>,
    last_zi_time_ms: Option<f64>,
    zi_count: u64,
    last_candidates: Vec<String>,
    last_candidates_time_ms: f64,
    offset_times: BTreeMap<usize, DoubleRingBuffer<4096>>,
}

impl Default for InputStats {
    fn default() -> Self {
        Self::new()
    }
}

fn limit_push(list: &mut Vec<f64>, value: f64) {
    list.push(value);
    if list.len() > INPUT_LOG_MAX_LEN {
        let drop = list.len() - INPUT_LOG_MAX_LEN;
        list.drain(0..drop);
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl InputStats {
    pub(crate) fn new() -> Self {
        Self {
            key_delta_times: Vec::new(),
            zi_delta_times: Vec::new(),
            last_key_time_ms: None,
            last_zi_time_ms: None,
            zi_count: 0,
            last_candidates: Vec::new(),
            last_candidates_time_ms: 0.0,
            offset_times: BTreeMap::new(),
        }
    }

    pub(crate) fn note_candidates(&mut self, keys: &str, cands: &[RankedCandidate]) {
        let now = now_ms() as f64;
        if self.last_key_time_ms.is_none() || keys.chars().count() == 1 {
            self.last_key_time_ms = Some(now);
            self.last_zi_time_ms = Some(now);
        } else if let Some(last) = self.last_key_time_ms {
            limit_push(&mut self.key_delta_times, now - last);
            self.last_key_time_ms = Some(now);
        }
        self.last_candidates.clear();
        self.last_candidates.reserve(cands.len());
        for c in cands {
            self.last_candidates.push(c.word.clone());
        }
        self.last_candidates_time_ms = now;
    }

    pub(crate) fn note_commit(&mut self, text: &str, is_new: bool, committed: bool) {
        let now = now_ms() as f64;
        let char_len = text.chars().count();
        let units = char_len.max(1) as f64;
        if is_new {
            if let Some(last_zi) = self.last_zi_time_ms {
                limit_push(&mut self.zi_delta_times, (now - last_zi) / units);
            }
            self.last_zi_time_ms = None;
            self.last_key_time_ms = None;
            self.zi_count = self.zi_count.saturating_add(char_len as u64);
        }
        if let Some(offset) = (committed && self.last_candidates_time_ms != 0.0)
            .then(|| self.last_candidates.iter().position(|w| w == text))
            .flatten()
        {
            self.offset_times
                .entry(offset)
                .or_default()
                .push(now - self.last_candidates_time_ms);
        }
        self.last_candidates.clear();
        self.last_candidates_time_ms = 0.0;
    }

    pub(crate) fn zi_count(&self) -> u64 {
        self.zi_count
    }

    pub(crate) fn last_candidate_count(&self) -> usize {
        self.last_candidates.len()
    }

    pub(crate) fn snapshot(&self) -> InputLogSnapshot {
        let mut offsets = BTreeMap::new();
        for (k, buf) in &self.offset_times {
            offsets.insert(k.to_string(), buf.to_vec());
        }
        InputLogSnapshot {
            key_delta_times: self.key_delta_times.clone(),
            last_key_time: self.last_key_time_ms,
            zi_delta_times: self.zi_delta_times.clone(),
            last_zi_time: self.last_zi_time_ms,
            zi_count: self.zi_count,
            last_candidates: LastCandidatesSnapshot {
                time: self.last_candidates_time_ms,
                candidates: self.last_candidates.clone(),
            },
            offset_times: offsets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_ring_buffer_fifo_overwrite() {
        let mut buf: DoubleRingBuffer<4> = DoubleRingBuffer::new();
        assert!(buf.is_empty());
        assert_eq!(buf.get(0), None);
        for i in 1..=6 {
            buf.push(i as f64);
        }
        assert_eq!(buf.len(), 4);
        assert_eq!(buf.to_vec(), vec![3.0, 4.0, 5.0, 6.0]);
        assert_eq!(buf.iter().collect::<Vec<_>>(), vec![3.0, 4.0, 5.0, 6.0]);
    }
}
