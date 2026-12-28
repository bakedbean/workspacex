//! Drains the agent_messages inbox and delivers each message into the target
//! instance's live session, tagged so the receiver knows it is peer mail.

use crate::data::messages::AgentMessage;
use crate::data::store::Store;

/// The banner injected into the receiving agent. Pure + testable.
///
/// Carries the message id so the receiver can cite it (`agent messages --id`,
/// `agent wait --after`) and recognise a message it already read through
/// `agent wait`, plus the exact reply command when there is an agent to reply
/// to. A sender-less message (a shell or an editor-hosted agent) has no one
/// to reply to, so it gets no hint.
pub fn delivery_banner(id: i64, from_label: Option<&str>, body: &str) -> String {
    match from_label {
        Some(f) => {
            format!("[message #{id} from {f}; reply with: wsx agent reply {id} <message>]\n{body}")
        }
        None => format!("[message #{id}]\n{body}"),
    }
}

/// Resolve the human-readable sender label for a message (None → CLI/human origin).
///
/// The sender is looked up GLOBALLY by instance id rather than within
/// `msg.workspace_id`, because a handoff is enqueued against the *target's*
/// workspace while its sender lives elsewhere. When the sender is in a
/// different workspace than the message, the label is qualified with
/// `<repo>/<slug> ` so the recipient can see where the work came from.
pub fn sender_label(store: &Store, msg: &AgentMessage) -> Option<String> {
    instance_label_relative_to(store, msg.from_agent_id?, msg.workspace_id)
}

/// An instance's label as seen from workspace `viewer`: the bare label when
/// the instance lives there, `<repo>/<slug> <label>` when it lives elsewhere.
/// `None` when the instance row no longer exists.
pub fn instance_label_relative_to(
    store: &Store,
    id: crate::data::store::AgentInstanceId,
    viewer: crate::data::store::WorkspaceId,
) -> Option<String> {
    let inst = store.workspace_agents_by_id(id).ok()??;
    let label = inst.label();
    if inst.workspace_id == viewer {
        return Some(label);
    }
    match workspace_ref(store, inst.workspace_id) {
        Some(origin) => Some(format!("{origin} {label}")),
        // The instance row resolved but its workspace or repo row didn't
        // (an inconsistent DB — `delete_workspace` clears `workspace_agents`
        // before `workspaces`, so a normal archive can't reach this): the
        // bare label is still better than dropping the sender entirely.
        None => Some(label),
    }
}

/// `<repo>/<slug>` for a workspace id, or None if either row is missing.
pub fn workspace_ref(store: &Store, ws: crate::data::store::WorkspaceId) -> Option<String> {
    let w = store.workspace_by_id(ws).ok()??;
    let repo = store
        .repos()
        .ok()?
        .into_iter()
        .find(|r| r.id == w.repo_id)?;
    Some(format!("{}/{}", repo.name, w.name))
}

/// What one queued message becomes in the target's terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Injection {
    /// Typed (or pasted) and submitted with Enter, once the agent is ready.
    Submit(String),
    /// Written as is, at once, with no Enter.
    Keys(Vec<u8>),
}

/// How `m` is injected, per its [`Delivery`](crate::data::messages::Delivery):
/// peer mail gets the banner, a person's text goes in verbatim, keystrokes
/// go in raw.
pub(crate) fn injection_for(store: &Store, m: &AgentMessage) -> Injection {
    use crate::data::messages::Delivery;
    match m.delivery {
        Delivery::Mail => {
            let from = sender_label(store, m);
            Injection::Submit(delivery_banner(m.id, from.as_deref(), &m.body))
        }
        Delivery::Verbatim => Injection::Submit(m.body.clone()),
        Delivery::Keys => Injection::Keys(m.body.as_bytes().to_vec()),
    }
}

/// `drop_reason` for a message whose target agent's binary is not installed.
pub(crate) const DROP_AGENT_MISSING: &str = "target agent's binary is not installed";

/// `drop_reason` for keystrokes sent to an agent with no live session:
/// starting one just to press a key at its fresh prompt would do harm.
pub(crate) const DROP_KEYS_NOT_RUNNING: &str = "target agent is not running";

/// `drop_reason` for keystrokes that waited too long to be delivered: the
/// prompt they answered has likely changed since.
pub(crate) const DROP_KEYS_EXPIRED: &str = "keystrokes expired before reaching the agent";

/// How long queued keystrokes stay deliverable. A keystroke answers what the
/// agent shows right now; one that waited out a dashboard restart or a long
/// stall would land on whatever prompt came next.
pub(crate) const KEYS_TTL_MS: i64 = 30_000;

/// `drop_reason` for a message whose target workspace has no worktree to
/// start the agent in.
pub(crate) const DROP_WORKTREE_MISSING: &str = "target workspace's worktree is missing";

/// How many times a message may fail to be injected before wsx stops retrying
/// it. Each attempt already waits `DELIVERY_TIMEOUT_MS` for the agent to become
/// ready, so exhausting the ceiling means the target has been unable to accept
/// input for many minutes.
pub(crate) const MAX_DELIVERY_ATTEMPTS: u32 = 5;

/// How long one injection waits for the target agent to be ready before giving
/// up and reporting failure.
///
/// Generously long on purpose. The wait is cheap (a detached task polling every
/// 50ms) and the common reasons for not being ready — a cold agent still
/// booting, or a live agent midway through a turn — resolve on their own. The
/// old 5s budget turned both into dropped messages.
pub(crate) const DELIVERY_TIMEOUT_MS: u64 = 120_000;

/// Quiet window the target's PTY must show before injecting, on top of
/// `ready_for_input`. Keeps a message from landing in the middle of a burst of
/// the agent's own output.
pub(crate) const DELIVERY_QUIET_MS: u64 = 400;

/// What one detached injection task reports back to the App loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeliveryOutcome {
    pub id: i64,
    /// The agent this message was being injected into. Lets the App tell when
    /// a target's whole batch has finished and a new worker may start.
    pub target: crate::data::store::AgentInstanceId,
    /// Whether the text actually reached the PTY. `false` means the target
    /// never became ready — the message must stay queued.
    pub written: bool,
    /// Whether an injection was actually tried. False for the tail of a batch
    /// abandoned after an earlier message failed: those were never offered to
    /// the agent, so they must not be charged an attempt.
    pub attempted: bool,
}

/// How often the drain re-runs while mail is still waiting on something the
/// DB can't announce — an agent that failed to spawn, a session that wasn't
/// ready. Without this the drain only fires on a sibling DB commit or a
/// reported outcome, and neither happens for those cases.
pub(crate) const MAIL_RETRY_INTERVAL_MS: u64 = 2_000;

/// Ceiling on the failed-ack backoff.
pub(crate) const MAX_ACK_BACKOFF_MS: u64 = 30_000;

/// Delay before retrying a `mark_delivered` that failed `fails` times already.
/// Doubling from 250ms, capped — a permanently broken DB then costs one write
/// and one log line every 30s instead of eight per second.
pub(crate) fn ack_backoff_delay_ms(fails: u32) -> u64 {
    250u64
        .checked_shl(fails)
        .unwrap_or(MAX_ACK_BACKOFF_MS)
        .min(MAX_ACK_BACKOFF_MS)
}

/// An ack whose DB write failed, parked until its backoff expires.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingAck {
    pub outcome: DeliveryOutcome,
    pub due_ms: u64,
    pub fails: u32,
}

/// Whether an injection worker is already running against `target`.
///
/// Injection is not atomic — a worker waits for its own quiet window, then
/// writes the body and the submitting CR 80ms apart. Two workers on one
/// session interleave those writes, so messages arrive out of order or with
/// one message's Enter spliced into another's text. One worker per target
/// and lane: keystrokes (`keys_ids`) run in a lane of their own, so pass
/// `keys` to ask about that lane, else about the text lane.
pub(crate) fn target_in_flight(
    in_flight: &std::collections::HashMap<i64, crate::data::store::AgentInstanceId>,
    target: crate::data::store::AgentInstanceId,
    keys_ids: &std::collections::HashSet<i64>,
    keys: bool,
) -> bool {
    in_flight
        .iter()
        .any(|(id, t)| *t == target && keys_ids.contains(id) == keys)
}

/// The queued messages worth dispatching right now: those with no injection
/// already in flight, and not past the attempt ceiling.
///
/// Exhausted messages are filtered out rather than marked delivered, so the row
/// survives for inspection instead of disappearing the way a dropped message
/// used to.
pub(crate) fn deliverable(
    pending: Vec<AgentMessage>,
    in_flight: &std::collections::HashMap<i64, crate::data::store::AgentInstanceId>,
    attempts: &std::collections::HashMap<i64, u32>,
) -> Vec<AgentMessage> {
    pending
        .into_iter()
        .filter(|m| !in_flight.contains_key(&m.id))
        .filter(|m| attempts.get(&m.id).copied().unwrap_or(0) < MAX_DELIVERY_ATTEMPTS)
        .collect()
}

/// Workspaces holding a queued message wsx has stopped trying to inject.
///
/// Derived from the queue itself rather than tracked alongside it: an exhausted
/// message is still an undelivered row, so `undelivered_messages` plus the
/// attempt counts is the whole story. That also means the flag clears itself
/// when the attempt counts reset (a wsx restart, which restarts the agents too).
pub(crate) fn stuck_workspaces(
    pending: &[AgentMessage],
    attempts: &std::collections::HashMap<i64, u32>,
) -> std::collections::HashSet<crate::data::store::WorkspaceId> {
    pending
        .iter()
        .filter(|m| attempts.get(&m.id).copied().unwrap_or(0) >= MAX_DELIVERY_ATTEMPTS)
        .map(|m| m.workspace_id)
        .collect()
}

impl crate::app::App {
    /// Whether the inbox should be drained now. True at startup (so mail
    /// queued while wsx was down is picked up) and whenever a scheduled retry
    /// has come due.
    pub(crate) fn mail_drain_due(&self, now_ms: u64) -> bool {
        matches!(self.next_mail_drain_ms, Some(t) if now_ms >= t)
    }

    /// Workspaces whose agents no message may start (`WorkspaceSync::resting`).
    fn resting_workspaces(
        &self,
    ) -> crate::error::Result<std::collections::HashSet<crate::data::store::WorkspaceId>> {
        let links = self.store.workspace_syncs()?;
        let resting = links.into_iter().filter(|l| l.resting);
        Ok(resting.map(|l| l.workspace_id).collect())
    }

    /// Ask for another drain `MAIL_RETRY_INTERVAL_MS` from `now_ms`, because
    /// something is still queued that no DB commit or outcome will announce.
    pub(crate) fn schedule_mail_retry(&mut self, now_ms: u64) {
        self.next_mail_drain_ms = Some(now_ms.saturating_add(MAIL_RETRY_INTERVAL_MS));
    }

    /// Stop the retry heartbeat — everything queued is either dispatched or
    /// permanently stuck, so only a DB commit or an outcome need wake us.
    pub(crate) fn clear_mail_retry(&mut self) {
        self.next_mail_drain_ms = None;
    }

    /// Retire a message we will never deliver (the target's binary isn't
    /// installed, or its worktree is gone) by marking it delivered with
    /// `reason`.
    ///
    /// The write can fail, and a dropped message has no injection task to
    /// report an outcome, so a failure here would strand the row with nothing
    /// left to wake the drain — the drain clears the heartbeat before dropping.
    /// Re-arm it instead.
    pub(crate) fn drop_message(&mut self, id: i64, reason: &str, now_ms: u64) {
        if let Err(e) = self.store.mark_dropped(id, reason) {
            tracing::warn!(
                error = %e,
                id,
                "deliver: dropping an undeliverable message failed; will retry"
            );
            self.schedule_mail_retry(now_ms);
        }
    }

    /// Move any parked acks whose backoff expired back onto the outcome queue.
    fn requeue_due_acks(&mut self, now_ms: u64) {
        if self.pending_acks.is_empty() {
            return;
        }
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_acks)
            .into_iter()
            .partition(|a| now_ms >= a.due_ms);
        self.pending_acks = waiting;
        if due.is_empty() {
            return;
        }
        let mut guard = self.delivery_outcomes.lock().unwrap();
        for ack in due {
            self.ack_fails.insert(ack.outcome.id, ack.fails);
            guard.push(ack.outcome);
        }
    }

    /// Apply the outcomes reported by finished injection tasks: mark the
    /// messages that actually landed as delivered, and count an attempt against
    /// the ones that didn't so they can be retried.
    ///
    /// Returns whether anything was applied, which is the run loop's signal to
    /// run `drain_agent_messages` again — a failed injection has to be
    /// redispatched by someone, and the external-change poll won't fire for it.
    pub(crate) fn apply_delivery_outcomes(&mut self) -> bool {
        let now_ms = crate::util::time::now_ms_u64();
        self.requeue_due_acks(now_ms);
        let outcomes: Vec<DeliveryOutcome> = {
            let mut guard = self.delivery_outcomes.lock().unwrap();
            if guard.is_empty() {
                return false;
            }
            std::mem::take(&mut *guard)
        };
        for outcome in &outcomes {
            if outcome.written {
                // The message reached the agent; only the bookkeeping is left.
                // If that write fails (a busy DB, say), keep the id in flight
                // and requeue the ack so a later tick retries it. Releasing it
                // here would let the next drain see a still-undelivered row and
                // inject the same brief a second time — a worse failure than
                // the one this path exists to prevent.
                if let Err(e) = self.store.mark_delivered(outcome.id) {
                    // Backed off rather than requeued outright: at tick rate a
                    // permanently failing ack would rewrite the row and log
                    // eight times a second forever.
                    let fails = self.ack_fails.remove(&outcome.id).unwrap_or(0);
                    tracing::warn!(
                        error = %e,
                        id = outcome.id,
                        fails = fails + 1,
                        "deliver: marking delivered failed; retrying the ack after backoff"
                    );
                    self.pending_acks.push(PendingAck {
                        outcome: *outcome,
                        due_ms: now_ms.saturating_add(ack_backoff_delay_ms(fails)),
                        fails: fails + 1,
                    });
                    continue;
                }
                self.delivering.remove(&outcome.id);
                self.delivery_attempts.remove(&outcome.id);
                self.ack_fails.remove(&outcome.id);
                continue;
            }
            self.delivering.remove(&outcome.id);
            if !outcome.attempted {
                // Abandoned tail of a failed batch — never offered to the
                // agent, so it keeps its full attempt budget.
                continue;
            }
            let attempts = self.delivery_attempts.entry(outcome.id).or_insert(0);
            *attempts += 1;
            if *attempts >= MAX_DELIVERY_ATTEMPTS {
                tracing::warn!(
                    id = outcome.id,
                    attempts = *attempts,
                    "deliver: giving up injecting agent message; it stays queued"
                );
            }
        }
        true
    }

    /// The keystroke lane of [`drain_agent_messages`](Self::drain_agent_messages).
    ///
    /// Keystrokes don't wait behind a text injection to the same agent: that
    /// one may be waiting minutes for the agent to be ready, and a permission
    /// dialog is exactly what keeps it from being ready, so a keystroke queued
    /// behind it could never answer the dialog. They keep their own one worker
    /// per target, so a `↓` then `⏎` still land in order. A text injection
    /// writes only once the agent is settled, i.e. not while it shows a dialog,
    /// so the two rarely overlap.
    ///
    /// Keystrokes are never retried into a new context: past
    /// [`KEYS_TTL_MS`], or with no live session to receive them, they are
    /// dropped.
    fn dispatch_keys(
        &mut self,
        keys: Vec<AgentMessage>,
        keys_ids: &std::collections::HashSet<i64>,
        now_ms: u64,
    ) {
        let mut groups: Vec<(crate::data::store::AgentInstanceId, Vec<AgentMessage>)> = Vec::new();
        for m in keys {
            if (now_ms as i64).saturating_sub(m.created_at) > KEYS_TTL_MS {
                self.drop_message(m.id, DROP_KEYS_EXPIRED, now_ms);
                continue;
            }
            match groups.iter_mut().find(|(t, _)| *t == m.target_agent_id) {
                Some((_, v)) => v.push(m),
                None => groups.push((m.target_agent_id, vec![m])),
            }
        }
        for (target, msgs) in groups {
            if target_in_flight(&self.delivering, target, keys_ids, true) {
                // Its worker will finish and report back, which re-drains.
                continue;
            }
            // Never start an agent for a keystroke: it would only land on
            // the fresh agent's prompt.
            let Some(sess) = self.session_for(target) else {
                for m in msgs {
                    self.drop_message(m.id, DROP_KEYS_NOT_RUNNING, now_ms);
                }
                continue;
            };
            for m in &msgs {
                self.delivering.insert(m.id, target);
            }
            let items: Vec<(i64, Vec<u8>)> = msgs
                .iter()
                .map(|m| (m.id, m.body.as_bytes().to_vec()))
                .collect();
            let outcomes = self.delivery_outcomes.clone();
            tokio::spawn(async move {
                let mut failed = false;
                for (i, (id, bytes)) in items.into_iter().enumerate() {
                    let (written, attempted) = if failed {
                        (false, false)
                    } else {
                        if i > 0 {
                            // Let the agent's TUI redraw between keys, so a
                            // `↓` moves the selection before the `⏎` reads it.
                            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        }
                        (sess.send_keys(&bytes).await, true)
                    };
                    failed |= !written;
                    outcomes.lock().unwrap().push(DeliveryOutcome {
                        id,
                        target,
                        written,
                        attempted,
                    });
                }
            });
        }
    }

    /// Deliver all undelivered inbox messages into their target sessions
    /// (spawning on demand). Best-effort; called from the tick when an
    /// external DB commit is detected or an injection reported back. Never
    /// blocks: the actual injection is a detached task because
    /// `send_text_when_settled` may wait minutes for the agent to be ready.
    ///
    /// Messages are grouped by target so that two messages to the same agent
    /// are delivered sequentially (in id/FIFO order) in a single detached
    /// task, preventing interleaving in the PTY.
    ///
    /// Nothing is marked delivered here. The injection task reports back
    /// through `delivery_outcomes` and `apply_delivery_outcomes` records the
    /// result — a message is only delivered once it has actually been written
    /// to the target's PTY.
    ///
    /// Outcome semantics per target:
    /// - `Ok(Ok)` + session found  → spawn one task, mark the ids in flight.
    /// - `Ok(AgentMissing)`        → binary not installed; drop (mark
    ///   delivered) so we never retry against a never-installable agent.
    /// - `Ok(WorktreeMissing)`     → a settled workspace has no worktree to
    ///   start the agent in; drop the same way rather than retry against a
    ///   workspace to archive.
    /// - `Ok(Refused)`             → an archive is in flight, or the create
    ///   has not made the worktree yet; leave pending and retry.
    /// - `Err(_)` (transient)      → leave pending; a later tick retries.
    ///   Do NOT mark delivered.
    /// - `Ok(Ok)` but no session   → leave pending to retry rather than
    ///   silently dropping (shouldn't happen right after a successful ensure).
    pub(crate) fn drain_agent_messages(&mut self) {
        let now_ms = crate::util::time::now_ms_u64();
        // Assume nothing is left over; the arms below re-arm the heartbeat if
        // they leave a message waiting on something no DB commit will announce.
        self.clear_mail_retry();
        let pending = match self.store.undelivered_messages() {
            Ok(p) => p,
            Err(_) => {
                // Transient read failure — nothing else will wake us.
                self.schedule_mail_retry(now_ms);
                return;
            }
        };
        self.msgs_queued = pending.len() as u32;
        // Recomputed before the dispatch filter, because the messages being
        // flagged are exactly the ones `deliverable` is about to drop.
        self.stuck_mail = stuck_workspaces(&pending, &self.delivery_attempts);
        // Ids of every queued keystroke message, in flight or not, so the two
        // lanes below can tell whose worker is busy on a target.
        let keys_ids: std::collections::HashSet<i64> = pending
            .iter()
            .filter(|m| m.delivery == crate::data::messages::Delivery::Keys)
            .map(|m| m.id)
            .collect();
        let pending = deliverable(pending, &self.delivering, &self.delivery_attempts);
        if pending.is_empty() {
            return;
        }
        let (keys, pending): (Vec<AgentMessage>, Vec<AgentMessage>) =
            pending.into_iter().partition(|m| keys_ids.contains(&m.id));
        self.dispatch_keys(keys, &keys_ids, now_ms);

        // Group by target, PRESERVING id order within each group
        // (undelivered_messages is ORDER BY id ASC). A Vec-of-(target,
        // Vec<msg>) keeps insertion order.
        let mut groups: Vec<(crate::data::store::AgentInstanceId, Vec<AgentMessage>)> = Vec::new();
        for msg in pending {
            match groups.iter_mut().find(|(t, _)| *t == msg.target_agent_id) {
                Some((_, v)) => v.push(msg),
                None => groups.push((msg.target_agent_id, vec![msg])),
            }
        }

        let Ok(resting) = self.resting_workspaces() else {
            self.schedule_mail_retry(now_ms);
            return;
        };
        for (target, msgs) in groups {
            // It came back here unasked: the user starts its agents, which
            // also schedules the next drain.
            if msgs.iter().any(|m| resting.contains(&m.workspace_id)) {
                continue;
            }
            // One injection worker per target. Messages that arrive while a
            // worker is mid-flight wait for it to finish rather than racing it
            // through the same PTY — checked before `ensure_instance_session`
            // so a busy target costs nothing.
            if target_in_flight(&self.delivering, target, &keys_ids, false) {
                continue;
            }
            // Resolve the target session ONCE per target. Quiet
            // (surface_missing=false) so a missing binary doesn't pop a modal
            // over the user's unrelated view.
            let session = match crate::app::ensure_instance_session(self, target, false) {
                Ok(crate::app::AttachReady::Ok) => self.session_for(target),
                Ok(crate::app::AttachReady::AgentMissing) => {
                    // Binary not installed: drop these messages (mark
                    // delivered) so we don't retry forever.
                    let ids: Vec<i64> = msgs.iter().map(|m| m.id).collect();
                    for id in ids {
                        self.drop_message(id, DROP_AGENT_MISSING, now_ms);
                    }
                    continue;
                }
                Ok(crate::app::AttachReady::WorktreeMissing) => {
                    // A settled workspace with no worktree to start the
                    // agent in, and none is coming back on its own. Drop
                    // like AgentMissing, rather than retry on every
                    // heartbeat for as long as the workspace goes unarchived.
                    let ids: Vec<i64> = msgs.iter().map(|m| m.id).collect();
                    for id in ids {
                        self.drop_message(id, DROP_WORKTREE_MISSING, now_ms);
                    }
                    continue;
                }
                Ok(crate::app::AttachReady::Refused) => {
                    // A live archive is tearing this workspace down, or its
                    // create has not made the worktree yet. Unlike
                    // AgentMissing this is expected to be temporary, so
                    // leave the messages pending rather than dropping them —
                    // same treatment as the transient-failure arm below.
                    self.schedule_mail_retry(now_ms);
                    continue;
                }
                Err(e) => {
                    // TRANSIENT failure (DB lock, PTY alloc, etc.): leave the
                    // messages pending so the next external-change tick retries.
                    // Do NOT mark delivered.
                    tracing::warn!(
                        error = %e,
                        target = target.0,
                        "deliver: ensure session failed; will retry"
                    );
                    self.schedule_mail_retry(now_ms);
                    continue;
                }
            };
            let Some(session) = session else {
                // Ok(Ok) but no session (shouldn't happen right after a
                // successful ensure): leave pending to retry rather than
                // silently dropping. Nothing will report an outcome for it,
                // so the heartbeat is the only thing that brings it back.
                self.schedule_mail_retry(now_ms);
                continue;
            };

            // Build one banner per message (FIFO), then deliver them
            // SEQUENTIALLY in a single detached task so two messages to the
            // same target can't interleave in the PTY. Order is preserved
            // (id order).
            let items: Vec<(i64, Injection)> = msgs
                .iter()
                .map(|m| (m.id, injection_for(&self.store, m)))
                .collect();
            for m in &msgs {
                self.delivering.insert(m.id, target);
            }
            let sess = session.clone();
            let outcomes = self.delivery_outcomes.clone();
            tokio::spawn(async move {
                let mut failed = false;
                for (id, injection) in items {
                    // Once one injection fails, abandon the rest of this
                    // target's batch rather than writing them out of order:
                    // report them unwritten AND unattempted so they are
                    // redispatched together, still in id order, on a later
                    // tick without being charged for an injection that never
                    // happened.
                    let (written, attempted) = if failed {
                        (false, false)
                    } else {
                        let ok = match &injection {
                            Injection::Submit(text) => {
                                sess.send_text_when_settled(
                                    text,
                                    DELIVERY_QUIET_MS,
                                    DELIVERY_TIMEOUT_MS,
                                )
                                .await
                            }
                            Injection::Keys(bytes) => sess.send_keys(bytes).await,
                        };
                        (ok, true)
                    };
                    failed |= !written;
                    outcomes.lock().unwrap().push(DeliveryOutcome {
                        id,
                        target,
                        written,
                        attempted,
                    });
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;

    /// A store with one workspace, one primary agent, and `n` queued messages
    /// to it. Returns the App plus the queued message ids in FIFO order.
    fn app_with_queued_messages(n: usize) -> (crate::app::App, Vec<i64>) {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "wsx/w",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let target = store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
        for i in 0..n {
            store
                .enqueue_message(ws, target.id, None, &format!("msg {i}"))
                .unwrap();
        }
        let ids = store
            .undelivered_messages()
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect();
        let app = crate::app::App::new(store, std::path::PathBuf::from("/tmp/wsx-test")).unwrap();
        (app, ids)
    }

    #[test]
    fn a_failed_injection_stays_queued_and_counts_an_attempt() {
        // The bug: the old code marked messages delivered when it SPAWNED the
        // injection task, so a `send_text_when_settled` that timed out without
        // writing lost the message permanently. A failed write must leave the
        // row undelivered so the next tick retries it.
        let (mut app, ids) = app_with_queued_messages(1);
        app.delivering
            .insert(ids[0], crate::data::store::AgentInstanceId(1));
        app.delivery_outcomes.lock().unwrap().push(DeliveryOutcome {
            id: ids[0],
            target: crate::data::store::AgentInstanceId(1),
            written: false,
            attempted: true,
        });

        assert!(app.apply_delivery_outcomes(), "an outcome was applied");
        assert_eq!(
            app.store.undelivered_messages().unwrap().len(),
            1,
            "a message that was never written must stay queued"
        );
        assert_eq!(app.delivery_attempts.get(&ids[0]), Some(&1));
        assert!(
            !app.delivering.contains_key(&ids[0]),
            "no longer in flight, so the next drain can retry it"
        );
    }

    #[test]
    fn injection_follows_the_messages_delivery() {
        use crate::data::messages::Delivery;
        let (app, _) = app_with_queued_messages(0);
        let ws = app.store.all_workspaces().unwrap()[0].id;
        let target = app.store.primary_instance_id(ws).unwrap().unwrap();
        let get = |body: &str, d: Delivery| {
            let id = app
                .store
                .enqueue_message_as(ws, target, None, body, d)
                .unwrap();
            let m = app.store.message_by_id(id).unwrap().unwrap();
            (id, injection_for(&app.store, &m))
        };
        let (id, mail) = get("hi", Delivery::Mail);
        assert_eq!(mail, Injection::Submit(format!("[message #{id}]\nhi")));
        assert_eq!(
            get("fix it", Delivery::Verbatim).1,
            Injection::Submit("fix it".into()),
            "a person's text goes in without the peer-mail banner"
        );
        assert_eq!(
            get("\x1b[B", Delivery::Keys).1,
            Injection::Keys(b"\x1b[B".to_vec())
        );
    }

    #[test]
    fn keys_for_an_agent_with_no_session_are_dropped_not_started() {
        use crate::data::messages::Delivery;
        let (mut app, _) = app_with_queued_messages(0);
        let ws = app.store.all_workspaces().unwrap()[0].id;
        let target = app.store.primary_instance_id(ws).unwrap().unwrap();
        let id = app
            .store
            .enqueue_message_as(ws, target, None, "1", Delivery::Keys)
            .unwrap();

        app.drain_agent_messages();

        let m = app.store.message_by_id(id).unwrap().unwrap();
        assert_eq!(m.drop_reason.as_deref(), Some(DROP_KEYS_NOT_RUNNING));
        assert!(app.session_for(target).is_none(), "no agent was started");
    }

    #[test]
    fn a_successful_injection_marks_the_message_delivered() {
        let (mut app, ids) = app_with_queued_messages(1);
        app.delivering
            .insert(ids[0], crate::data::store::AgentInstanceId(1));
        app.delivery_outcomes.lock().unwrap().push(DeliveryOutcome {
            id: ids[0],
            target: crate::data::store::AgentInstanceId(1),
            written: true,
            attempted: true,
        });

        assert!(app.apply_delivery_outcomes());
        assert!(app.store.undelivered_messages().unwrap().is_empty());
        assert!(app.delivering.is_empty());
    }

    #[test]
    fn a_drop_whose_db_write_fails_reschedules_the_drain() {
        // The AgentMissing arm drops a message by marking it delivered. If
        // that write fails the row is still queued, and nothing else will wake
        // the drain for it — the drain had just cleared the heartbeat and no
        // injection task exists to report an outcome.
        let (mut app, ids) = app_with_queued_messages(1);
        app.clear_mail_retry();
        app.store
            .conn()
            .execute("DROP TABLE agent_messages", [])
            .unwrap();

        app.drop_message(ids[0], DROP_AGENT_MISSING, 10_000);

        assert!(
            app.mail_drain_due(10_000 + MAIL_RETRY_INTERVAL_MS),
            "a failed drop must leave the heartbeat armed"
        );
    }

    #[test]
    fn a_drop_that_succeeds_leaves_the_heartbeat_alone() {
        let (mut app, ids) = app_with_queued_messages(1);
        app.clear_mail_retry();

        app.drop_message(ids[0], DROP_AGENT_MISSING, 10_000);

        assert!(app.store.undelivered_messages().unwrap().is_empty());
        let row = app.store.message_by_id(ids[0]).unwrap().unwrap();
        assert_eq!(row.drop_reason.as_deref(), Some(DROP_AGENT_MISSING));
        assert!(!app.mail_drain_due(u64::MAX), "a clean drop needs no retry");
    }

    #[test]
    fn a_message_to_a_workspace_without_a_worktree_is_dropped() {
        // The worktree is not coming back on its own, so retrying would go on
        // every heartbeat until the workspace is archived.
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        // A spawn that got past the guard fails as AgentMissing instead of
        // launching a real agent.
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let (mut app, ids) = app_with_queued_messages(1);
        app.store.set_setting("mcp_mirror", "off").unwrap();
        assert!(
            !std::path::Path::new("/tmp/r/w").exists(),
            "the fixture's worktree must not exist"
        );
        // Settled: a create that is still running is the next test's case.
        let ws = app.workspaces[0].1.id;
        app.store
            .set_workspace_state(ws, crate::data::store::WorkspaceState::Ready)
            .unwrap();

        app.drain_agent_messages();

        let row = app.store.message_by_id(ids[0]).unwrap().unwrap();
        assert_eq!(row.drop_reason.as_deref(), Some(DROP_WORKTREE_MISSING));
        assert!(app.delivering.is_empty(), "nothing may be injected");
        assert!(!app.mail_drain_due(u64::MAX), "a clean drop needs no retry");
    }

    #[test]
    fn draining_to_a_primary_without_a_worktree_leaves_the_users_modal_alone() {
        // The drain runs in the background. Dropping the message is right, but
        // popping the missing-worktree error over whatever the user has open
        // is not.
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let (mut app, ids) = app_with_queued_messages(1);
        app.store.set_setting("mcp_mirror", "off").unwrap();
        let ws = app.workspaces[0].1.id;
        app.store
            .set_workspace_state(ws, crate::data::store::WorkspaceState::Ready)
            .unwrap();
        app.modal = Some(crate::ui::modal::Modal::Error {
            message: "something the user is reading".to_string(),
        });

        app.drain_agent_messages();

        let row = app.store.message_by_id(ids[0]).unwrap().unwrap();
        assert_eq!(row.drop_reason.as_deref(), Some(DROP_WORKTREE_MISSING));
        assert!(
            matches!(
                &app.modal,
                Some(crate::ui::modal::Modal::Error { message })
                    if message == "something the user is reading"
            ),
            "got {:?}",
            app.modal
        );
    }

    #[test]
    fn a_message_to_a_workspace_still_being_created_waits_for_its_worktree() {
        // The create inserts the row before `git worktree add` runs. A message
        // queued in that window must be kept and retried, not dropped as if
        // the worktree were gone for good.
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let (mut app, ids) = app_with_queued_messages(1);
        app.store.set_setting("mcp_mirror", "off").unwrap();
        assert_eq!(
            app.workspaces[0].1.state,
            crate::data::store::WorkspaceState::Pending
        );

        let now = crate::util::time::now_ms_u64();
        app.drain_agent_messages();

        let row = app.store.message_by_id(ids[0]).unwrap().unwrap();
        assert!(row.delivered_at.is_none(), "the message must stay queued");
        assert!(row.drop_reason.is_none());
        assert!(
            app.mail_drain_due(now + MAIL_RETRY_INTERVAL_MS + 1),
            "the drain must come back for it"
        );
        assert!(app.modal.is_none());
    }

    #[test]
    fn ack_backoff_grows_and_is_capped() {
        // A permanently failing ack used to rewrite the DB and log a WARN on
        // every 125ms tick, forever.
        assert_eq!(ack_backoff_delay_ms(0), 250);
        assert_eq!(ack_backoff_delay_ms(1), 500);
        assert_eq!(ack_backoff_delay_ms(2), 1_000);
        assert_eq!(ack_backoff_delay_ms(99), MAX_ACK_BACKOFF_MS);
        assert!(ack_backoff_delay_ms(7) <= MAX_ACK_BACKOFF_MS);
    }

    #[test]
    fn a_queued_message_is_drained_at_startup() {
        // Nothing else triggers a drain for rows that were already queued when
        // wsx started: `App::new` snapshots `last_data_version`, so
        // `poll_external_changes` sees no edge, and no outcome exists yet.
        // Without an explicit startup drain those messages sit forever.
        let (app, _ids) = app_with_queued_messages(1);
        assert!(
            app.mail_drain_due(crate::util::time::now_ms_u64()),
            "a fresh App must drain the inbox on its first tick"
        );
    }

    #[test]
    fn a_scheduled_retry_is_not_due_until_its_deadline() {
        let (mut app, _ids) = app_with_queued_messages(1);
        app.schedule_mail_retry(10_000);
        assert!(!app.mail_drain_due(10_000 + MAIL_RETRY_INTERVAL_MS - 1));
        assert!(app.mail_drain_due(10_000 + MAIL_RETRY_INTERVAL_MS));
    }

    #[test]
    fn nothing_left_to_deliver_stops_the_retry_heartbeat() {
        let (mut app, _ids) = app_with_queued_messages(1);
        app.clear_mail_retry();
        assert!(
            !app.mail_drain_due(u64::MAX),
            "an empty inbox must not keep waking the drain"
        );
    }

    #[test]
    fn a_failed_ack_backs_off_instead_of_retrying_every_tick() {
        let (mut app, ids) = app_with_queued_messages(1);
        app.delivering
            .insert(ids[0], crate::data::store::AgentInstanceId(1));
        app.delivery_outcomes.lock().unwrap().push(DeliveryOutcome {
            id: ids[0],
            target: crate::data::store::AgentInstanceId(1),
            written: true,
            attempted: true,
        });
        app.store
            .conn()
            .execute("DROP TABLE agent_messages", [])
            .unwrap();

        app.apply_delivery_outcomes();
        assert!(
            app.delivery_outcomes.lock().unwrap().is_empty(),
            "the failed ack is held for its backoff, not requeued immediately"
        );
        assert_eq!(app.pending_acks.len(), 1, "it is parked for a later retry");
        assert!(
            app.delivering.contains_key(&ids[0]),
            "still in flight, so no drain can reinject it"
        );
    }

    #[test]
    fn a_failed_ack_retries_the_db_write_without_reinjecting() {
        // The message DID reach the agent; only the `delivered_at` write
        // failed. Clearing the in-flight mark here would let the next drain
        // dispatch the row again and the agent would act on the same brief
        // twice — worse than the loss this PR is fixing. The ack is retried
        // instead, and the row stays in flight until it sticks.
        let (mut app, ids) = app_with_queued_messages(1);
        app.delivering
            .insert(ids[0], crate::data::store::AgentInstanceId(1));
        app.delivery_outcomes.lock().unwrap().push(DeliveryOutcome {
            id: ids[0],
            target: crate::data::store::AgentInstanceId(1),
            written: true,
            attempted: true,
        });
        // Force `mark_delivered` to error the way a locked/ousted DB would.
        app.store
            .conn()
            .execute("DROP TABLE agent_messages", [])
            .unwrap();

        assert!(app.apply_delivery_outcomes());
        assert!(
            app.delivering.contains_key(&ids[0]),
            "a message whose ack failed must stay in flight so no drain \
             redispatches it"
        );
        assert_eq!(
            app.pending_acks
                .iter()
                .map(|a| a.outcome)
                .collect::<Vec<_>>(),
            vec![DeliveryOutcome {
                id: ids[0],
                target: crate::data::store::AgentInstanceId(1),
                written: true,
                attempted: true
            }],
            "the ack is parked so a later tick retries the DB write"
        );
    }

    #[test]
    fn apply_delivery_outcomes_is_a_no_op_when_nothing_reported() {
        let (mut app, _ids) = app_with_queued_messages(1);
        assert!(
            !app.apply_delivery_outcomes(),
            "no outcomes reported means no redelivery work to do"
        );
    }

    #[test]
    fn a_target_with_a_worker_in_flight_blocks_a_second_one() {
        // Two injection tasks against one Session each wait for their own
        // quiet window and then write body-then-CR with an 80ms gap. Run
        // concurrently they interleave, reversing FIFO order or splicing one
        // message's Enter into the other's text. Only one worker per target.
        let (_app, ids) = app_with_queued_messages(2);
        let target = crate::data::store::AgentInstanceId(42);
        let other = crate::data::store::AgentInstanceId(43);
        let delivering = std::collections::HashMap::from([(ids[0], target)]);

        assert!(target_in_flight(
            &delivering,
            target,
            &Default::default(),
            false
        ));
        assert!(!target_in_flight(
            &delivering,
            other,
            &Default::default(),
            false
        ));
        assert!(
            !target_in_flight(
                &std::collections::HashMap::new(),
                target,
                &Default::default(),
                false
            ),
            "nothing in flight leaves every target free"
        );
    }

    #[test]
    fn a_tail_item_that_was_never_attempted_does_not_burn_an_attempt() {
        // When the head of a batch fails, the rest are abandoned to preserve
        // FIFO order. Charging them an attempt would exhaust their budget
        // without a single injection ever being tried against them.
        let (mut app, ids) = app_with_queued_messages(2);
        let target = crate::data::store::AgentInstanceId(1);
        app.delivering.insert(ids[0], target);
        app.delivering.insert(ids[1], target);
        let mut queue = app.delivery_outcomes.lock().unwrap();
        queue.push(DeliveryOutcome {
            id: ids[0],
            target,
            written: false,
            attempted: true,
        });
        queue.push(DeliveryOutcome {
            id: ids[1],
            target,
            written: false,
            attempted: false,
        });
        drop(queue);

        assert!(app.apply_delivery_outcomes());
        assert_eq!(
            app.delivery_attempts.get(&ids[0]),
            Some(&1),
            "the head was actually attempted"
        );
        assert_eq!(
            app.delivery_attempts.get(&ids[1]),
            None,
            "the abandoned tail was never injected, so it owes no attempt"
        );
        assert!(
            app.delivering.is_empty(),
            "both are released for the next drain"
        );
    }

    #[tokio::test]
    async fn keys_are_not_held_behind_a_text_injection_in_flight() {
        // A text injection waits for the agent to be ready, which a permission
        // dialog prevents; the keystroke answering that dialog must not queue
        // behind it.
        use crate::data::messages::Delivery;
        let (mut app, _) = app_with_queued_messages(0);
        let ws = app.store.all_workspaces().unwrap()[0].id;
        let target = app.store.primary_instance_id(ws).unwrap().unwrap();
        app.sessions.insert_fake_session_for(
            target,
            AgentKind::Claude,
            crate::pty::session::SessionStatus::Running { pid: 1 },
        );
        let text = app
            .store
            .enqueue_message_as(ws, target, None, "hi", Delivery::Verbatim)
            .unwrap();
        app.delivering.insert(text, target);
        let key = app
            .store
            .enqueue_message_as(ws, target, None, "1", Delivery::Keys)
            .unwrap();

        app.drain_agent_messages();

        assert_eq!(app.delivering.get(&key), Some(&target), "the key went out");
        assert_eq!(app.delivering.len(), 2, "the text is untouched");
    }

    #[test]
    fn stale_keys_are_dropped_not_delivered() {
        use crate::data::messages::Delivery;
        let (mut app, _) = app_with_queued_messages(0);
        let ws = app.store.all_workspaces().unwrap()[0].id;
        let target = app.store.primary_instance_id(ws).unwrap().unwrap();
        let id = app
            .store
            .enqueue_message_as(ws, target, None, "1", Delivery::Keys)
            .unwrap();
        app.store
            .conn()
            .execute("UPDATE agent_messages SET created_at = 0", [])
            .unwrap();

        app.drain_agent_messages();

        let m = app.store.message_by_id(id).unwrap().unwrap();
        assert_eq!(m.drop_reason.as_deref(), Some(DROP_KEYS_EXPIRED));
    }

    #[test]
    fn a_finished_batch_frees_its_target_for_the_next_drain() {
        let (mut app, ids) = app_with_queued_messages(2);
        let target = crate::data::store::AgentInstanceId(1);
        app.delivering.insert(ids[0], target);
        app.delivering.insert(ids[1], target);
        app.delivery_outcomes.lock().unwrap().push(DeliveryOutcome {
            id: ids[0],
            target,
            written: true,
            attempted: true,
        });

        app.apply_delivery_outcomes();
        assert!(
            target_in_flight(&app.delivering, target, &Default::default(), false),
            "one message of the batch is still in flight"
        );

        app.delivery_outcomes.lock().unwrap().push(DeliveryOutcome {
            id: ids[1],
            target,
            written: true,
            attempted: true,
        });
        app.apply_delivery_outcomes();
        assert!(
            !target_in_flight(&app.delivering, target, &Default::default(), false),
            "the batch is done; the target accepts a new worker"
        );
    }

    #[test]
    fn stuck_workspaces_flags_only_the_attempt_exhausted() {
        let (app, ids) = app_with_queued_messages(2);
        let pending = app.store.undelivered_messages().unwrap();
        let ws = pending[0].workspace_id;
        let attempts =
            std::collections::HashMap::from([(ids[0], MAX_DELIVERY_ATTEMPTS), (ids[1], 1)]);

        assert_eq!(
            stuck_workspaces(&pending, &attempts),
            std::collections::HashSet::from([ws]),
        );
        assert!(
            stuck_workspaces(&pending, &std::collections::HashMap::new()).is_empty(),
            "a message still being retried is not stuck"
        );
    }

    #[test]
    fn deliverable_skips_messages_already_in_flight() {
        // `drain_agent_messages` runs on every tick while a delivery is
        // waiting for the agent to settle. Without this filter each tick would
        // spawn another injection task for the same row and the agent would
        // receive the message several times.
        let (app, ids) = app_with_queued_messages(2);
        let pending = app.store.undelivered_messages().unwrap();
        let in_flight =
            std::collections::HashMap::from([(ids[0], crate::data::store::AgentInstanceId(1))]);

        let out = deliverable(pending, &in_flight, &std::collections::HashMap::new());

        assert_eq!(
            out.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![ids[1]],
            "the in-flight message must not be dispatched twice"
        );
    }

    #[test]
    fn deliverable_gives_up_after_the_attempt_ceiling() {
        let (app, ids) = app_with_queued_messages(2);
        let pending = app.store.undelivered_messages().unwrap();
        let attempts =
            std::collections::HashMap::from([(ids[0], MAX_DELIVERY_ATTEMPTS), (ids[1], 1)]);

        let out = deliverable(pending, &std::collections::HashMap::new(), &attempts);

        assert_eq!(
            out.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![ids[1]],
            "an exhausted message stops being retried, but is not dropped"
        );
    }

    #[test]
    fn banner_tags_sender() {
        assert_eq!(
            delivery_banner(561, Some("claude#2"), "hi"),
            "[message #561 from claude#2; reply with: wsx agent reply 561 <message>]\nhi"
        );
        assert_eq!(delivery_banner(7, None, "hi"), "[message #7]\nhi");
    }

    #[test]
    fn sender_label_qualifies_a_cross_workspace_origin() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "workspacex", "wsx")
            .unwrap();
        let mk = |name: &str, path: &str| {
            store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch: &format!("wsx/{name}"),
                    worktree_path: std::path::Path::new(path),
                    yolo: false,
                    agent: AgentKind::Claude,
                    shared: false,
                })
                .unwrap()
        };
        let origin = mk("parent-task", "/tmp/r/parent-task");
        let child = mk("child-task", "/tmp/r/child-task");
        let sender = store
            .add_primary_agent(origin, AgentKind::Claude, 1)
            .unwrap();
        let target = store
            .add_primary_agent(child, AgentKind::Claude, 1)
            .unwrap();

        // A handoff: enqueued against the TARGET's workspace, sent from `origin`.
        store
            .enqueue_message(child, target.id, Some(sender.id), "TASK: build it")
            .unwrap();
        let msg = store.undelivered_messages().unwrap().pop().unwrap();

        let label = sender_label(&store, &msg);
        assert_eq!(label.as_deref(), Some("workspacex/parent-task claude"));
        assert_eq!(
            delivery_banner(msg.id, label.as_deref(), "TASK: build it"),
            format!(
                "[message #{0} from workspacex/parent-task claude; \
                 reply with: wsx agent reply {0} <message>]\nTASK: build it",
                msg.id
            )
        );
    }

    #[test]
    fn sender_label_resolves_originating_instance() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "wsx/w",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        // Primary claude (ordinal 1 -> bare label "claude") is the sender;
        // a codex instance is the target.
        let sender = store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
        let target = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        store
            .enqueue_message(ws, target.id, Some(sender.id), "review please")
            .unwrap();
        let msg = store.undelivered_messages().unwrap().pop().unwrap();
        assert_eq!(sender_label(&store, &msg).as_deref(), Some("claude"));

        // A message with no originating instance (human/CLI origin) yields None.
        store.enqueue_message(ws, target.id, None, "hi").unwrap();
        let from_cli = store
            .undelivered_messages()
            .unwrap()
            .into_iter()
            .find(|m| m.from_agent_id.is_none())
            .unwrap();
        assert_eq!(sender_label(&store, &from_cli), None);
    }
}
