/**
 * Bounded reconnect policy and teardown-safe timers (C16g).
 *
 * # Why this is its own module
 *
 * The owner's report was "一直重连中" (reconnecting forever). Two separate defects can produce
 * that and both are structural, so they are fixed structurally rather than by tweaking a
 * number:
 *
 *  1. **The budget must be exhaustible.** A reconnect budget that any success path resets
 *     (a fresh `stream_open`, a transport fallback, a reader reopen) is not a bound: an
 *     unfixable stream — an unsupported codec, an engine that always answers 500 — can
 *     cycle forever. [`ReconnectBudget`] only resets on a **decoded frame**, and when it
 *     runs out it reports a terminal decision that the controller must act on.
 *
 *  2. **No timer may outlive the tile.** Every scheduled wake-up is registered in a
 *     [`TimerBag`]; `close()` and the terminal path drain it, so a tile that was torn down
 *     (removed from the grid, stream switched, layout changed) cannot be woken up later and
 *     cannot resurrect a session. `setTimeout` handles that are merely dropped are not
 *     enough: the callback would still run.
 */

/** Renderer-side ceiling on reconnect cycles without a decoded frame. */
export const MAX_RECONNECT_CYCLES = 8;

/** One decision from the reconnect budget. */
export type RetryDecision =
  /** Retry after `delayMs`; `attempt` is 1-based. */
  | { kind: "retry"; attempt: number; delayMs: number }
  /** The budget is spent: the tile must reach its terminal state, never retry again. */
  | { kind: "terminal"; attempt: number; reason: "exhausted" };

/**
 * A monotonic, exhaustible reconnect budget.
 *
 * Deliberately **not** resettable by anything except [`ReconnectBudget::onDecodedFrame`]:
 * that is the only event that proves the stream works, so it is the only event that may
 * give the tile another allowance of attempts.
 */
export class ReconnectBudget {
  private attempts = 0;

  constructor(private readonly max: number = MAX_RECONNECT_CYCLES) {
    if (!Number.isInteger(max) || max < 1) throw new Error("invalid reconnect budget");
  }

  /** Attempts consumed so far. */
  get used(): number {
    return this.attempts;
  }

  /** Remaining attempts before the budget is spent. */
  get remaining(): number {
    return Math.max(0, this.max - this.attempts);
  }

  /** Whether the next `next()` call would be terminal. */
  get exhausted(): boolean {
    return this.attempts >= this.max;
  }

  /**
   * Consumes one attempt and returns what the controller must do.
   *
   * The delay is the bounded exponential backoff below; it is returned rather than slept
   * here so the controller can register the timer with its [`TimerBag`].
   */
  next(): RetryDecision {
    if (this.exhausted) {
      return { kind: "terminal", attempt: this.attempts, reason: "exhausted" };
    }
    this.attempts += 1;
    return { kind: "retry", attempt: this.attempts, delayMs: reconnectDelay(this.attempts) };
  }

  /** A decoded frame proved the stream works: the allowance starts over. */
  onDecodedFrame(): void {
    this.attempts = 0;
  }

  /**
   * A **new engine instance** (new ephemeral port) invalidates the failures the old one
   * produced; the tile deserves a full allowance against the new engine. This is not a
   * success path: it only ever runs when the origin changes, never on a retry of the same
   * broken stream.
   */
  reset(): void {
    this.attempts = 0;
  }
}

/**
 * Bounded exponential backoff: 500 ms, 1 s, 2 s, 4 s, then 8 s cap.
 *
 * Mirrors `crates/player`'s `reconnect_delay` so the renderer and the core cannot disagree
 * about the shape of the backoff.
 */
export function reconnectDelay(attempt: number): number {
  const safe = Math.max(1, Math.floor(attempt));
  return Math.min(8000, 500 * 2 ** Math.min(safe - 1, 4));
}

/**
 * Every timer this tile scheduled, so teardown can cancel all of them.
 *
 * A dropped `setTimeout` handle is not a cancellation: the callback still fires. This bag
 * makes "the tile is closed" and "a wake-up is pending" mutually exclusive.
 *
 * Disposal also **releases** anyone waiting on a cancelled timer (see [`TimerBag.onDispose`]):
 * cancelling a backoff must unwind the awaiting code path, not leave a promise pending
 * forever. The waiter is released only to observe that the tile is closed; it must not do any
 * work (the controller checks `closed`/`terminated` right after the await).
 */
export class TimerBag {
  private readonly timers = new Set<ReturnType<typeof setTimeout>>();
  private readonly disposeListeners = new Set<() => void>();
  private disposed = false;

  /** Schedules one wake-up; after `dispose()` nothing is scheduled at all. */
  schedule(callback: () => void, delayMs: number): void {
    if (this.disposed) return;
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      // A callback that was queued before `dispose()` must not run after it.
      if (this.disposed) return;
      callback();
    }, Math.max(0, delayMs));
    this.timers.add(timer);
  }

  /**
   * Runs `listener` when the bag is disposed (immediately if it already is).
   *
   * Returns an unsubscribe function so a normal completion does not leak the listener.
   */
  onDispose(listener: () => void): () => void {
    if (this.disposed) {
      listener();
      return () => undefined;
    }
    this.disposeListeners.add(listener);
    return () => {
      this.disposeListeners.delete(listener);
    };
  }

  /** Number of live timers (test/diagnostics only). */
  get size(): number {
    return this.timers.size;
  }

  /** Whether teardown ran (no further timer can be scheduled or fire). */
  get isDisposed(): boolean {
    return this.disposed;
  }

  /** Cancels every live timer, releases waiters and refuses new timers. Idempotent. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
    const listeners = [...this.disposeListeners];
    this.disposeListeners.clear();
    for (const listener of listeners) listener();
  }
}
