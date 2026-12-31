use std::time::{Duration, Instant};

use crate::input_state::InputStateMachine;

/// Budget for a selection key (space/digit/punctuation) pressed while the
/// backend is still loading candidates.
pub const CANDIDATE_REFRESH_WAIT: Duration = Duration::from_millis(400);

/// Waits for an in-flight candidate request so a selection key can use the
/// refreshed candidates. Returns `true` only when fresh candidates are available.
///
/// The `seq` snapshot is captured **before** calling `drain`: results already
/// queued (or enqueued while draining) are then observed by the drain itself,
/// instead of dead-waiting for the next result on a sequence number that already moved.
pub fn wait_for_candidate_refresh<D, S, W>(
    input: &mut InputStateMachine,
    mut drain: D,
    mut snapshot_seq: S,
    mut wait_since: W,
    timeout: Duration,
) -> bool
where
    D: FnMut(&mut InputStateMachine),
    S: FnMut() -> u64,
    W: FnMut(u64, Duration) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let seq = snapshot_seq();
        drain(input);
        if input.has_fresh_candidates() {
            return true;
        }
        if !input.loading() || !input.composing() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let remaining = (deadline - now).max(Duration::from_millis(1));
        if !wait_since(seq, remaining) {
            return false;
        }
    }
}
