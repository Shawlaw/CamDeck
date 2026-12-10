/**
 * Typed IPC client.
 *
 * Renderer→core channel (C04 gate review): the loopback-served page does **not** use
 * Tauri IPC. Tauri treats the page as `Origin::Remote`, so `invoke` would need a
 * capability naming the page origin — impossible to pin for an ephemeral runtime port and
 * a standing grant if widened to any loopback port. Instead the shell's same-origin
 * loopback server exposes `POST /api/ipc` with this exact typed surface (see
 * `docs/ui/design.md` §Renderer→core channel). The same endpoint is served by the
 * synthetic mock backend in browsers (Vite dev / screenshot harness), so one code path is
 * exercised in every environment.
 *
 * Arguments are validated before they leave the renderer and results are validated on
 * arrival; a malformed payload becomes a typed `IpcFailure`, never partially applied
 * state.
 */

import {
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type IpcErrorCode,
  type IpcErrorPayload,
} from "./types";
import { ValidationError, validateCommandArgs, validateCommandResult } from "./validate";

/** Path of the loopback control API (must match `server::CONTROL_PATH` in Rust). */
export const CONTROL_PATH = "/api/ipc";

export interface RawTransport {
  readonly kind: string;
  invoke(command: string, payload: unknown): Promise<unknown>;
}

/** Typed failure raised for every IPC error (transport or command level). */
export class IpcFailure extends Error {
  readonly code: IpcErrorCode;
  readonly detail: Record<string, unknown>;

  constructor(error: IpcErrorPayload) {
    super(error.code);
    this.name = "IpcFailure";
    this.code = error.code;
    this.detail = error.detail as Record<string, unknown>;
  }

  static internal(reason: string): IpcFailure {
    return new IpcFailure({ code: "internal", detail: { reason } });
  }

  static fromUnknown(raw: unknown): IpcFailure {
    if (raw instanceof IpcFailure) return raw;
    if (raw && typeof raw === "object" && typeof (raw as { code?: unknown }).code === "string") {
      const candidate = raw as { code: string; detail?: unknown };
      if (isErrorCode(candidate.code)) {
        return new IpcFailure({
          code: candidate.code,
          detail:
            candidate.detail && typeof candidate.detail === "object"
              ? (candidate.detail as Record<string, unknown>)
              : {},
        } as IpcErrorPayload);
      }
    }
    return IpcFailure.internal("transport_error");
  }
}

function isErrorCode(value: string): value is IpcErrorCode {
  // C16d: `cloud` was missing from this list, so every cloud failure that arrived through
  // `fromUnknown` (the path used for transport-level rejections) degraded to
  // `internal/transport_error`. That discarded the typed cloud class *and*, with it, the
  // Xiaomi business code — part of why the owner only ever saw a generic failure. The list
  // now matches every variant of `IpcErrorPayload`.
  return [
    "invalid_argument",
    "not_picked",
    "cancelled",
    "unavailable",
    "persistence",
    "cloud",
    "camera",
    "internal",
  ].includes(value);
}

/** True when the page runs inside the Tauri WebView2/WebKit shell (diagnostics only). */
export function isTauriShell(): boolean {
  if (typeof window === "undefined") return false;
  return typeof (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ ===
    "object";
}

/**
 * Same-origin loopback control transport.
 *
 * The endpoint is server-relative and there are no cross-origin requests; `credentials`
 * stays same-origin (the control API has no auth header — loopback + same-origin checks in
 * the Rust server are the boundary, C08 adds per-stream capability headers for media only).
 */
export class LoopbackTransport implements RawTransport {
  readonly kind = "loopback";

  constructor(private readonly endpoint = CONTROL_PATH) {}

  async invoke(command: string, payload: unknown): Promise<unknown> {
    const response = await fetch(this.endpoint, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ command, payload: payload ?? {} }),
      cache: "no-store",
      credentials: "same-origin",
    });
    let body: unknown;
    try {
      body = await response.json();
    } catch {
      throw IpcFailure.internal("control_response_not_json");
    }
    const envelope = body as { ok?: boolean; data?: unknown; error?: unknown };
    if (!response.ok && envelope.ok !== false) {
      throw IpcFailure.internal("control_http_error");
    }
    if (!envelope.ok) throw IpcFailure.fromUnknown(envelope.error);
    return envelope.data;
  }
}

/** Chooses the transport for the current page. */
export function createTransport(): RawTransport {
  return new LoopbackTransport();
}

export interface IpcClient {
  readonly transport: string;
  call<K extends CommandName>(command: K, args?: CommandArgs<K>): Promise<CommandResult<K>>;
}

/** Creates the validating IPC client around a transport. */
export function createIpcClient(transport: RawTransport = createTransport()): IpcClient {
  return {
    transport: transport.kind,
    async call<K extends CommandName>(
      command: K,
      args?: CommandArgs<K>,
    ): Promise<CommandResult<K>> {
      const payload = args ?? ({} as CommandArgs<K>);
      try {
        validateCommandArgs(command, payload);
      } catch (error) {
        if (error instanceof ValidationError) {
          throw new IpcFailure({
            code: "invalid_argument",
            detail: { field: error.path, reason: "client_argument_schema" },
          });
        }
        throw IpcFailure.internal("client_argument_schema");
      }
      let raw: unknown;
      try {
        raw = await transport.invoke(command, payload);
      } catch (error) {
        throw IpcFailure.fromUnknown(error);
      }
      try {
        return validateCommandResult(command, raw) as CommandResult<K>;
      } catch {
        throw IpcFailure.internal("response_schema");
      }
    },
  };
}
