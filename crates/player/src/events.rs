//! Core→renderer event queue: the frozen `events_poll` contract (ADR-0004 §5.1).
//!
//! This is the **only** core→renderer directive path in 1.0: the renderer polls
//! `events_poll { afterSeq }` over the same-origin control API and advances a cursor.
//! There are no Tauri events, no SSE and no WebSocket.
//!
//! Frozen semantics implemented here (and tested):
//!
//! * every event gets a per-process monotonically increasing `seq` starting at `1`, never
//!   reused or reset by engine restart, account switch or tile churn;
//! * a per-app queue of at most [`MAX_QUEUE_EVENTS`] events; repeated **non-terminal**
//!   `player-directive` events with the same `(tile, op)` coalesce into one retained entry
//!   (original `seq`, latest payload); repeated unchanged `engine-status` coalesces
//!   consecutively;
//! * **terminal** events (`session-revoked`, `player-directive` with `op = Close`) are
//!   sticky: never dropped or coalesced away until acknowledged by a cursor past their
//!   `seq`; on overflow the oldest non-terminal events are evicted first, and if only
//!   terminal events remain the response flags `resyncRequired` while keeping them;
//! * a response carries at most [`MAX_EVENTS_PER_POLL`] events and at most
//!   [`MAX_RESPONSE_BYTES`] serialized bytes, truncating only at event boundaries;
//! * a gap/too-old cursor (`afterSeq < oldestSeq - 1`) or a cursor ahead of the latest
//!   seq returns `resyncRequired = true` with `oldestSeq`.

use serde::{Deserialize, Serialize};

/// Maximum events retained in the per-app queue.
pub const MAX_QUEUE_EVENTS: usize = 256;
/// Maximum events returned by one poll.
pub const MAX_EVENTS_PER_POLL: usize = 64;
/// Maximum serialized response size (the HTTP control envelope adds a few bytes; the
/// event array itself stays below this bound).
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// Engine status carried by an `engine-status` event (ADR-0004 §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineStatusKind {
    /// Supervisor is starting the engine.
    Starting,
    /// Health check passed.
    Ready,
    /// Engine crashed/stopped and a bounded restart is scheduled.
    Restarting,
    /// Restart budget exhausted.
    Failed,
}

/// Payload of an `engine-status` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineStatusPayload {
    /// Current state.
    pub state: EngineStatusKind,
    /// Fixed-code reason (never raw engine text with credentials).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Engine version reported by a health check, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
}

/// Core-originated per-tile directive operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectiveOpKind {
    /// Close the tile (terminal).
    Close,
    /// Set the tile's mute state.
    SetMuted,
    /// Obtain a new capability via `issue_capability` before the next request.
    RefreshCapability,
}

/// Payload of a `player-directive` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlayerDirectivePayload {
    /// Grid tile index.
    pub tile: u32,
    /// Operation.
    pub op: DirectiveOpKind,
    /// Mute state for `SetMuted` (absent otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    /// Fixed-code reason (optional).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Why the session was revoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokeReason {
    /// User signed out.
    Logout,
    /// Account switched.
    AccountSwitched,
}

/// Payload of a `session-revoked` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRevokedPayload {
    /// Why the session ended.
    pub reason: RevokeReason,
}

/// One retained event.
/// Payload body of one event. Serialized as the nested `payload` object of [`AppEvent`]
/// (ADR-0004 §5.1), never flattened into the event object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventPayload {
    /// Supervisor state changed.
    EngineStatus(EngineStatusPayload),
    /// Core-driven tile action.
    PlayerDirective(PlayerDirectivePayload),
    /// All tiles must close and in-memory capabilities be dropped.
    SessionRevoked(SessionRevokedPayload),
}

impl EventPayload {
    /// Frozen wire kind name.
    pub fn kind(&self) -> EventKind {
        match self {
            EventPayload::EngineStatus(_) => EventKind::EngineStatus,
            EventPayload::PlayerDirective(_) => EventKind::PlayerDirective,
            EventPayload::SessionRevoked(_) => EventKind::SessionRevoked,
        }
    }
}

impl Serialize for EventPayload {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            EventPayload::EngineStatus(payload) => payload.serialize(serializer),
            EventPayload::PlayerDirective(payload) => payload.serialize(serializer),
            EventPayload::SessionRevoked(payload) => payload.serialize(serializer),
        }
    }
}

/// Event kinds on the wire (`engine-status` / `player-directive` / `session-revoked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    /// Supervisor state changed.
    EngineStatus,
    /// Core-driven tile action.
    PlayerDirective,
    /// Session revoked (logout/account switch/credential invalidation).
    SessionRevoked,
}

impl EventKind {
    /// Frozen wire name.
    pub fn wire(self) -> &'static str {
        match self {
            EventKind::EngineStatus => "engine-status",
            EventKind::PlayerDirective => "player-directive",
            EventKind::SessionRevoked => "session-revoked",
        }
    }
}

impl EventPayload {
    /// Whether this event is sticky until acknowledged.
    pub fn is_terminal(&self) -> bool {
        match self {
            EventPayload::SessionRevoked(_) => true,
            EventPayload::PlayerDirective(directive) => directive.op == DirectiveOpKind::Close,
            EventPayload::EngineStatus(_) => false,
        }
    }

    /// Coalescing identity for non-terminal directives: same tile + same op.
    fn directive_key(&self) -> Option<(u32, DirectiveOpKind)> {
        match self {
            EventPayload::PlayerDirective(directive) if !self.is_terminal() => {
                Some((directive.tile, directive.op))
            }
            _ => None,
        }
    }
}

/// One event as returned over the wire: exactly `{ seq, kind, payload }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEvent {
    /// Monotonic sequence number.
    pub seq: u64,
    /// Event kind (frozen wire enum).
    pub kind: EventKind,
    /// Nested payload object (never flattened into the event).
    pub payload: EventPayload,
}

impl Serialize for AppEvent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("AppEvent", 3)?;
        state.serialize_field("seq", &self.seq)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("payload", &self.payload)?;
        state.end()
    }
}

/// Wire name of an event kind (used by tests and the renderer).
pub fn event_kind(event: &AppEvent) -> &'static str {
    event.kind.wire()
}

/// Result of one `events_poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PollResponse {
    /// Retained events with `seq > afterSeq`, ascending.
    pub events: Vec<AppEvent>,
    /// Cursor for the next poll.
    pub next_seq: u64,
    /// Events were lost/coalesced away or the cursor was invalid.
    pub resync_required: bool,
    /// First retained seq; `None` when the queue is empty.
    pub oldest_seq: Option<u64>,
}

/// Bounded, coalescing queue with sticky terminal events.
#[derive(Debug, Default)]
pub struct EventQueue {
    next_seq: u64,
    events: Vec<AppEvent>,
    overflowed: bool,
}

impl EventQueue {
    /// New empty queue (next seq = 1).
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of retained events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the queue is empty.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Latest assigned sequence (0 before the first event).
    pub fn latest_seq(&self) -> u64 {
        self.next_seq
    }

    /// First retained seq, if any.
    pub fn oldest_seq(&self) -> Option<u64> {
        self.events.first().map(|event| event.seq)
    }

    /// Pushes an engine status, coalescing consecutively unchanged statuses.
    pub fn push_engine_status(&mut self, payload: EngineStatusPayload) -> u64 {
        if let Some(last) = self.events.last()
            && matches!(&last.payload, EventPayload::EngineStatus(previous) if *previous == payload)
        {
            return last.seq;
        }
        self.assign(EventPayload::EngineStatus(payload))
    }

    /// Pushes a player directive. Non-terminal directives with the same `(tile, op)`
    /// coalesce into the retained entry (original seq, latest payload).
    pub fn push_player_directive(&mut self, payload: PlayerDirectivePayload) -> u64 {
        let candidate = EventPayload::PlayerDirective(payload);
        if let Some((tile, op)) = candidate.directive_key()
            && let Some(existing) = self.events.iter_mut().find(|event| {
                matches!(&event.payload, EventPayload::PlayerDirective(directive)
                    if directive.tile == tile && directive.op == op && !event.payload.is_terminal())
            })
        {
            existing.payload = candidate;
            return existing.seq;
        }
        self.assign(candidate)
    }

    /// Pushes a terminal `Close` directive (sticky, never coalesced away).
    pub fn push_close_directive(&mut self, payload: PlayerDirectivePayload) -> u64 {
        debug_assert_eq!(payload.op, DirectiveOpKind::Close);
        self.assign(EventPayload::PlayerDirective(payload))
    }

    /// Pushes a sticky `session-revoked` event.
    pub fn push_session_revoked(&mut self, payload: SessionRevokedPayload) -> u64 {
        self.assign(EventPayload::SessionRevoked(payload))
    }

    fn assign(&mut self, payload: EventPayload) -> u64 {
        self.next_seq += 1;
        let seq = self.next_seq;
        let kind = payload.kind();
        self.events.push(AppEvent { seq, kind, payload });
        self.enforce_bounds();
        seq
    }

    /// Enforces the 256-entry queue: evict the oldest non-terminal events first. If only
    /// terminal events remain, keep them and remember that a resync is required.
    fn enforce_bounds(&mut self) {
        while self.events.len() > MAX_QUEUE_EVENTS {
            match self
                .events
                .iter()
                .position(|event| !event.payload.is_terminal())
            {
                Some(index) => {
                    self.events.remove(index);
                    self.overflowed = true;
                }
                None => {
                    // Only terminal events remain: they are retained, and the client is
                    // told to resync on the next poll.
                    self.overflowed = true;
                    break;
                }
            }
        }
    }

    /// Handles `events_poll { afterSeq }`.
    ///
    /// `next_seq` is the last included event's seq or `after_seq` when nothing is
    /// included; the renderer immediately polls again while data remains.
    pub fn poll(&mut self, after_seq: u64) -> PollResponse {
        let oldest = self.oldest_seq();
        let latest = self.next_seq;

        // Cursor ahead of everything we ever assigned: client is corrupt/behind a reset.
        if after_seq > latest {
            return PollResponse {
                events: Vec::new(),
                next_seq: latest,
                resync_required: true,
                oldest_seq: oldest,
            };
        }

        let mut resync = false;
        if let Some(oldest_seq) = oldest
            && after_seq + 1 < oldest_seq
        {
            // Events between the cursor and the retained window were evicted or
            // coalesced away.
            resync = true;
        }
        if self.overflowed {
            resync = true;
        }

        let mut events = Vec::new();
        let mut bytes = 0usize;
        let mut cursor = after_seq;
        for event in self.events.iter().filter(|event| event.seq > after_seq) {
            if events.len() >= MAX_EVENTS_PER_POLL {
                break;
            }
            let encoded = serde_json::to_vec(event).unwrap_or_default();
            if !events.is_empty() && bytes + encoded.len() > MAX_RESPONSE_BYTES {
                break;
            }
            if events.is_empty() && encoded.len() > MAX_RESPONSE_BYTES {
                // A single event that cannot fit the response bound is a C08 internal
                // failure plus a resync, never a truncated event.
                resync = true;
                break;
            }
            bytes += encoded.len();
            cursor = event.seq;
            events.push(event.clone());
        }

        // `overflowed` is cleared once the client cursor has advanced into the retained
        // window; the flag exists so an eviction is never silently swallowed.
        if resync {
            self.overflowed = false;
        }
        PollResponse {
            events,
            next_seq: cursor,
            resync_required: resync,
            oldest_seq: oldest,
        }
    }

    /// Drops retained events at or below `seq` (cursor acknowledgement). Terminal events
    /// are retained until the cursor passes them, which the caller signals by polling.
    pub fn acknowledge(&mut self, seq: u64) {
        self.events.retain(|event| event.seq > seq);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(state: EngineStatusKind) -> EngineStatusPayload {
        EngineStatusPayload {
            state,
            reason: None,
            engine_version: None,
        }
    }

    fn directive(tile: u32, op: DirectiveOpKind, muted: Option<bool>) -> PlayerDirectivePayload {
        PlayerDirectivePayload {
            tile,
            op,
            muted,
            reason: None,
        }
    }

    #[test]
    fn sequence_starts_at_one_and_is_monotonic_across_kinds() {
        let mut queue = EventQueue::new();
        let a = queue.push_engine_status(engine(EngineStatusKind::Starting));
        let b = queue.push_player_directive(directive(0, DirectiveOpKind::SetMuted, Some(true)));
        let c = queue.push_session_revoked(SessionRevokedPayload {
            reason: RevokeReason::Logout,
        });
        assert_eq!((a, b, c), (1, 2, 3));
        let poll = queue.poll(0);
        assert_eq!(poll.events.len(), 3);
        assert_eq!(poll.next_seq, 3);
        assert!(!poll.resync_required);
        assert_eq!(poll.oldest_seq, Some(1));
        let seqs: Vec<u64> = poll.events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        let kinds: Vec<&str> = poll.events.iter().map(event_kind).collect();
        assert_eq!(
            kinds,
            vec!["engine-status", "player-directive", "session-revoked"]
        );
    }

    #[test]
    fn acknowledgement_is_the_cursor() {
        let mut queue = EventQueue::new();
        queue.push_engine_status(engine(EngineStatusKind::Starting));
        queue.push_engine_status(engine(EngineStatusKind::Ready));
        let first = queue.poll(0);
        assert_eq!(first.events.len(), 2);
        let second = queue.poll(first.next_seq);
        assert!(second.events.is_empty());
        assert_eq!(second.next_seq, first.next_seq);
        assert_eq!(second.oldest_seq, Some(1));
    }

    #[test]
    fn non_terminal_directives_coalesce_by_tile_and_op() {
        let mut queue = EventQueue::new();
        let first =
            queue.push_player_directive(directive(0, DirectiveOpKind::SetMuted, Some(true)));
        let second =
            queue.push_player_directive(directive(0, DirectiveOpKind::SetMuted, Some(false)));
        assert_eq!(first, second, "same (tile, op) keeps the original seq");
        // Different tile / different op do not coalesce.
        let other_tile =
            queue.push_player_directive(directive(1, DirectiveOpKind::SetMuted, Some(true)));
        let other_op =
            queue.push_player_directive(directive(0, DirectiveOpKind::RefreshCapability, None));
        assert_ne!(first, other_tile);
        assert_ne!(first, other_op);
        let poll = queue.poll(0);
        assert_eq!(poll.events.len(), 3);
        let muted = poll.events.iter().find_map(|event| match &event.payload {
            EventPayload::PlayerDirective(directive)
                if directive.tile == 0 && directive.op == DirectiveOpKind::SetMuted =>
            {
                Some(directive.muted)
            }
            _ => None,
        });
        assert_eq!(muted, Some(Some(false)), "latest payload wins");
    }

    #[test]
    fn unchanged_engine_status_coalesces_consecutively() {
        let mut queue = EventQueue::new();
        queue.push_engine_status(engine(EngineStatusKind::Ready));
        queue.push_engine_status(engine(EngineStatusKind::Ready));
        assert_eq!(queue.len(), 1);
        queue.push_engine_status(engine(EngineStatusKind::Restarting));
        queue.push_engine_status(engine(EngineStatusKind::Ready));
        assert_eq!(queue.len(), 3);
    }

    #[test]
    fn terminal_close_is_sticky_and_not_coalesced_away() {
        let mut queue = EventQueue::new();
        let close = queue.push_close_directive(directive(0, DirectiveOpKind::Close, None));
        queue.push_player_directive(directive(0, DirectiveOpKind::SetMuted, Some(true)));
        // The SetMuted is a separate retained entry; the Close is still retained.
        let poll = queue.poll(0);
        assert!(
            poll.events
                .iter()
                .any(|event| event.seq == close && event.payload.is_terminal())
        );
        // Deliver and acknowledge the close; it disappears only after the cursor passes it.
        let after_close = queue.poll(close);
        assert!(!after_close.events.iter().any(|event| event.seq == close));
    }

    #[test]
    fn overflow_evicts_non_terminal_first_and_reports_resync() {
        let mut queue = EventQueue::new();
        let terminal = queue.push_close_directive(directive(9, DirectiveOpKind::Close, None));
        for tile in 0..(MAX_QUEUE_EVENTS as u32 + 10) {
            queue.push_player_directive(directive(tile, DirectiveOpKind::SetMuted, Some(true)));
        }
        assert!(queue.len() <= MAX_QUEUE_EVENTS);
        let poll = queue.poll(0);
        assert!(poll.resync_required, "eviction must surface resyncRequired");
        assert!(
            poll.events.iter().any(|event| event.seq == terminal),
            "terminal Close must survive overflow"
        );
        // oldestSeq is the first retained event, and the cursor is past the evicted range.
        assert!(poll.oldest_seq.is_some());
    }

    #[test]
    fn response_is_capped_at_64_events_and_truncates_only_at_boundaries() {
        let mut queue = EventQueue::new();
        for attempt in 0..(MAX_EVENTS_PER_POLL as u32 + 20) {
            queue.push_player_directive(directive(
                attempt,
                DirectiveOpKind::SetMuted,
                Some(attempt % 2 == 0),
            ));
        }
        let first = queue.poll(0);
        assert_eq!(first.events.len(), MAX_EVENTS_PER_POLL);
        assert_eq!(first.next_seq, first.events.last().unwrap().seq);
        let second = queue.poll(first.next_seq);
        assert!(!second.events.is_empty());
        assert!(second.events[0].seq > first.next_seq);
        assert_eq!(second.events[0].seq, first.next_seq + 1);
    }

    #[test]
    fn older_cursor_reports_gap_resync() {
        let mut queue = EventQueue::new();
        let first =
            queue.push_player_directive(directive(0, DirectiveOpKind::SetMuted, Some(true)));
        queue.acknowledge(first);
        let second =
            queue.push_player_directive(directive(1, DirectiveOpKind::SetMuted, Some(true)));
        assert_eq!(second, first + 1);
        let poll = queue.poll(0);
        assert!(
            poll.resync_required,
            "cursor older than the retained window"
        );
        assert_eq!(poll.oldest_seq, Some(second));
        assert_eq!(poll.events.len(), 1);
    }

    #[test]
    fn cursor_ahead_reports_resync_without_events() {
        let mut queue = EventQueue::new();
        queue.push_engine_status(engine(EngineStatusKind::Ready));
        let poll = queue.poll(999);
        assert!(poll.events.is_empty());
        assert!(poll.resync_required);
        assert_eq!(poll.next_seq, 1);
        assert_eq!(poll.oldest_seq, Some(1));
    }

    #[test]
    fn wire_shape_matches_the_frozen_schema() {
        let mut queue = EventQueue::new();
        queue.push_engine_status(EngineStatusPayload {
            state: EngineStatusKind::Ready,
            reason: None,
            engine_version: Some("test".into()),
        });
        queue.push_player_directive(directive(2, DirectiveOpKind::SetMuted, Some(true)));
        let value = serde_json::to_value(queue.poll(0)).expect("serialize");
        assert_eq!(value["nextSeq"], 2);
        assert_eq!(value["resyncRequired"], false);
        assert_eq!(value["oldestSeq"], 1);
        assert_eq!(value["events"][0]["kind"], "engine-status");
        assert_eq!(value["events"][0]["payload"]["state"], "ready");
        assert_eq!(value["events"][1]["kind"], "player-directive");
        assert_eq!(value["events"][1]["payload"]["tile"], 2);
        assert_eq!(value["events"][1]["payload"]["op"], "set_muted");
        assert_eq!(value["events"][1]["payload"]["muted"], true);
        // The frozen schema is exactly {seq, kind, payload}; a flattened payload field is a
        // contract break and must fail this test (C08-R01).
        let mut event_keys: Vec<&str> = value["events"][0]
            .as_object()
            .expect("event object")
            .keys()
            .map(String::as_str)
            .collect();
        event_keys.sort_unstable();
        assert_eq!(event_keys, vec!["kind", "payload", "seq"]);
        assert!(
            value["events"][0]["state"].is_null(),
            "payload must not be flattened"
        );
        assert!(
            value["events"][1]["tile"].is_null(),
            "payload must not be flattened"
        );
    }

    #[test]
    fn acknowledge_prunes_delivered_events_and_prevents_churn() {
        let mut queue = EventQueue::new();
        let terminal = queue.push_close_directive(directive(0, DirectiveOpKind::Close, None));
        queue.push_player_directive(directive(1, DirectiveOpKind::SetMuted, Some(true)));
        // Cursor at the terminal seq: it is retained until acknowledged, then pruned.
        let first = queue.poll(0);
        assert_eq!(first.events.len(), 2);
        queue.acknowledge(terminal);
        assert_eq!(queue.len(), 1);
        let second = queue.poll(terminal);
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.next_seq, terminal + 1);
        assert!(
            !second.resync_required,
            "acknowledged cursor must not churn"
        );
        queue.acknowledge(terminal + 1);
        assert!(queue.is_empty());
    }

    #[test]
    fn response_is_capped_by_serialized_bytes_too() {
        let mut queue = EventQueue::new();
        // Force the byte bound: 64 events whose payloads approach the 64 KiB response cap.
        for tile in 0..MAX_EVENTS_PER_POLL as u32 {
            queue.push_player_directive(PlayerDirectivePayload {
                tile,
                op: DirectiveOpKind::SetMuted,
                muted: Some(true),
                reason: Some("x".repeat(1_200)),
            });
        }
        let first = queue.poll(0);
        assert!(
            first.events.len() < MAX_EVENTS_PER_POLL,
            "byte cap must truncate first"
        );
        let bytes = serde_json::to_vec(&first).expect("serialize");
        assert!(
            bytes.len() <= MAX_RESPONSE_BYTES + 64,
            "response exceeds the 64 KiB bound"
        );
        // Truncation happens only at event boundaries: the cursor is the last included seq.
        assert_eq!(first.next_seq, first.events.last().expect("event").seq);
        let second = queue.poll(first.next_seq);
        assert!(!second.events.is_empty());
        assert_eq!(second.events[0].seq, first.next_seq + 1);
    }
}
