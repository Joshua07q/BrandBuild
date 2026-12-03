import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// HTTP mode is chosen by env at import time, so each case re-imports the module.
async function accountsModule() {
  vi.resetModules();
  vi.stubEnv("NEXT_PUBLIC_API_MODE", "http");
  vi.stubEnv("NEXT_PUBLIC_API_URL", "http://api.test");
  return import("./accounts");
}

describe("startConnect in http mode", () => {
  let fetchMock: ReturnType<typeof vi.fn>;
  const assign = vi.fn();

  beforeEach(() => {
    fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("location", { ...window.location, assign });
  });

  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    assign.mockReset();
  });

  function respond(status: number, body: unknown) {
    return Promise.resolve(
      new Response(JSON.stringify(body), {
        status,
        headers: { "content-type": "application/json" },
      }),
    );
  }

  it("creates the channel then asks the API for the authorize url", async () => {
    fetchMock
      .mockImplementationOnce(() => respond(201, { data: { id: "ch-1", provider: "instagram", status: "disconnected" } }))
      .mockImplementationOnce(() => respond(200, { data: { provider: "instagram", authorization_url: null } }));
    const { startConnect } = await accountsModule();

    const res = await startConnect("ig");

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(String(fetchMock.mock.calls[0][0])).toContain("/v1/channels");
    expect(String(fetchMock.mock.calls[1][0])).toContain("/v1/channels/ch-1/oauth/start");
    // No provider credentials: say so, never navigate to a dead route.
    expect(res).toEqual({ ok: false, error: "unsupported" });
    expect(assign).not.toHaveBeenCalled();
  });

  it("redirects only when the API returns a real url", async () => {
    fetchMock
      .mockImplementationOnce(() => respond(201, { data: { id: "ch-2", provider: "linkedin", status: "disconnected" } }))
      .mockImplementationOnce(() =>
        respond(200, { data: { provider: "linkedin", authorization_url: "https://linkedin.test/oauth?x=1" } }),
      );
    const { startConnect } = await accountsModule();

    await startConnect("li");

    expect(assign).toHaveBeenCalledWith("https://linkedin.test/oauth?x=1");
  });

  it("never calls the old /v1/accounts/oauth route", async () => {
    fetchMock
      .mockImplementationOnce(() => respond(201, { data: { id: "ch-3", provider: "tiktok", status: "disconnected" } }))
      .mockImplementationOnce(() => respond(200, { data: { authorization_url: null } }));
    const { startConnect } = await accountsModule();
    await startConnect("tt");
    for (const call of fetchMock.mock.calls) {
      expect(String(call[0])).not.toContain("/accounts/oauth/");
    }
  });
});
