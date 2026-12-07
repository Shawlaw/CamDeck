import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createIpcClient,
  IpcFailure,
  isTauriShell,
  LoopbackTransport,
  type RawTransport,
} from "../src/ipc/client";
import { fixtureDeviceList, fixtureLayout, fixtureSettings } from "./fixtures";

function fakeTransport(impl: (command: string, payload: unknown) => unknown): {
  transport: RawTransport;
  calls: Array<{ command: string; payload: unknown }>;
} {
  const calls: Array<{ command: string; payload: unknown }> = [];
  return {
    calls,
    transport: {
      kind: "fake",
      async invoke(command, payload) {
        calls.push({ command, payload });
        return impl(command, payload);
      },
    },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

describe("typed IPC client", () => {
  it("validates arguments before they reach the transport", async () => {
    const fake = fakeTransport(() => null);
    const client = createIpcClient(fake.transport);
    await expect(
      client.call("layout_set", { layout: { ...fixtureLayout, slots: [] } }),
    ).rejects.toMatchObject({ code: "invalid_argument" });
    expect(fake.calls).toHaveLength(0);
  });

  it("accepts valid arguments and returns schema-validated results", async () => {
    const fake = fakeTransport(() => fixtureDeviceList);
    const client = createIpcClient(fake.transport);
    const list = await client.call("device_list", { refresh: true });
    expect(list.devices).toHaveLength(fixtureDeviceList.devices.length);
    expect(fake.calls[0]).toEqual({ command: "device_list", payload: { refresh: true } });
  });

  it("rejects a malformed response instead of poisoning the store", async () => {
    const fake = fakeTransport(() => ({ devices: "nope" }));
    const client = createIpcClient(fake.transport);
    await expect(client.call("device_list", {})).rejects.toMatchObject({
      code: "internal",
      detail: { reason: "response_schema" },
    });
  });

  it("passes typed command errors through unchanged", async () => {
    const fake = fakeTransport(() => {
      throw { code: "cancelled", detail: { kind: "snapshot" } };
    });
    const client = createIpcClient(fake.transport);
    const failure = await client.call("snapshot_dir_pick", { kind: "snapshot" }).catch((e) => e);
    expect(failure).toBeInstanceOf(IpcFailure);
    expect(failure.code).toBe("cancelled");
    expect(failure.detail).toEqual({ kind: "snapshot" });
  });

  it("maps unknown transport failures to a typed internal error", async () => {
    const fake = fakeTransport(() => {
      throw new Error("socket closed");
    });
    const client = createIpcClient(fake.transport);
    await expect(client.call("engine_status", {})).rejects.toMatchObject({
      code: "internal",
      detail: { reason: "transport_error" },
    });
  });

  it("posts the typed envelope to the same-origin control endpoint", async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({ ok: true, data: fixtureSettings }),
    }));
    vi.stubGlobal("fetch", fetchMock);
    const transport = new LoopbackTransport();
    const result = await transport.invoke("settings_get", {});
    expect(result).toEqual(fixtureSettings);
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe("/api/ipc");
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ command: "settings_get", payload: {} });
  });

  it("turns a typed error envelope into an IpcFailure", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        status: 200,
        json: async () => ({
          ok: false,
          error: { code: "not_picked", detail: { kind: "snapshot" } },
        }),
      })),
    );
    const transport = new LoopbackTransport();
    await expect(transport.invoke("settings_set", {})).rejects.toMatchObject({
      code: "not_picked",
    });
  });

  it("reports non-JSON control responses as typed internal errors", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        status: 200,
        json: async () => {
          throw new Error("not json");
        },
      })),
    );
    const transport = new LoopbackTransport();
    await expect(transport.invoke("app_origin", {})).rejects.toMatchObject({
      code: "internal",
      detail: { reason: "control_response_not_json" },
    });
  });

  it("detects whether the page runs inside the Tauri shell", () => {
    expect(isTauriShell()).toBe(false);
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = { invoke: () => {} };
    expect(isTauriShell()).toBe(true);
  });
});
