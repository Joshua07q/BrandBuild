"use client";

import { useCallback, useEffect, useState } from "react";
import { Button } from "@/components/ui/Button";
import {
  CONNECTABLE,
  cancelConnect,
  disconnectAccount,
  listAccounts,
  startConnect,
} from "@/lib/api/accounts";
import type { AccountPlatform, ConnectedAccount } from "@/lib/api/types";

const STATUS_COPY: Record<string, { label: string; tone: string }> = {
  connected: { label: "Connected", tone: "bg-[#E7F6EC] text-[#0B7A3B]" },
  connecting: { label: "Waiting for the platform tab", tone: "bg-[#FFF4E5] text-[#8A5300]" },
  declined: { label: "Connection declined", tone: "bg-[#FDECEA] text-[#B42318]" },
  disconnected: { label: "Not connected", tone: "bg-[#F1F3F1] text-[#5A625C]" },
};

function nameFor(platform: string) {
  return CONNECTABLE.find((c) => c.id === platform)?.name ?? platform;
}

function badgeFor(platform: string) {
  const meta = CONNECTABLE.find((c) => c.id === platform);
  return { badge: meta?.badge ?? platform.slice(0, 2).toUpperCase(), bg: meta?.bg ?? "#5A625C" };
}

/**
 * Accounts screen: the one place a tenant sees which social accounts are
 * linked and can disconnect or finish a connection. Reads and writes go
 * through /v1/web/accounts, so a cross-tenant id can only ever 404.
 */
export function AccountsScreen() {
  const [accounts, setAccounts] = useState<ConnectedAccount[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(async () => {
    const res = await listAccounts();
    if (res.ok) setAccounts(res.data ?? []);
    else setNotice("Could not load connected accounts.");
    setLoading(false);
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function run(key: string, action: () => Promise<{ ok: boolean; error?: string }>, after?: () => void) {
    setBusy(key);
    setNotice(null);
    const res = await action();
    setBusy(null);
    if (!res.ok) {
      setNotice(
        res.error === "unsupported"
          ? "This platform needs OAuth app credentials before it can be linked. The workspace owner has to add them; nothing was linked."
          : "That did not go through. Try again.",
      );
    }
    after?.();
    await load();
  }

  return (
    <div className="mx-auto flex w-full max-w-3xl flex-col gap-6 pt-6">
      <header className="flex flex-col gap-1">
        <h1 className="m-0 font-display text-[34px] font-bold tracking-[-0.03em]">Accounts</h1>
        <p className="m-0 text-[15px] text-[#5A625C]">
          Social accounts linked to this workspace. Posts can only publish to a connected account.
        </p>
      </header>

      {notice && (
        <p className="m-0 rounded-xl bg-[#FDECEA] px-4 py-3 text-[14px] text-[#B42318]">{notice}</p>
      )}

      {loading ? (
        <p className="m-0 text-[15px] text-[#5A625C]">Loading accounts...</p>
      ) : (
        <ul className="m-0 flex list-none flex-col gap-3 p-0">
          {CONNECTABLE.map((meta) => {
            const account = accounts.find((a) => a.platform === meta.id);
            const status = account?.status ?? "disconnected";
            const copy = STATUS_COPY[status] ?? STATUS_COPY.disconnected;
            return (
              <li
                key={meta.id}
                className="flex items-center gap-4 rounded-2xl border border-[#E4E7E4] bg-white px-4 py-4"
              >
                <span
                  className="grid size-11 shrink-0 place-items-center rounded-xl text-[13px] font-bold text-white"
                  style={{ background: account ? badgeFor(account.platform).bg : meta.bg }}
                  aria-hidden
                >
                  {account ? badgeFor(account.platform).badge : meta.badge}
                </span>
                <div className="flex min-w-0 flex-1 flex-col">
                  <span className="text-[15px] font-semibold text-[#121714]">
                    {nameFor(account?.platform ?? meta.id)}
                  </span>
                  <span className="truncate text-[13px] text-[#5A625C]">
                    {account?.handle || meta.blurb}
                  </span>
                </div>
                <span className={`rounded-full px-3 py-1 text-[12px] font-semibold ${copy.tone}`}>
                  {copy.label}
                </span>
                <div className="flex items-center gap-2">
                  {status === "connected" ? (
                    <Button
                      variant="outline"
                      disabled={busy === meta.id}
                      onClick={() => void run(meta.id, () => disconnectAccount(meta.id as AccountPlatform))}
                    >
                      Disconnect
                    </Button>
                  ) : status === "connecting" || status === "declined" ? (
                    <Button
                      variant="outline"
                      disabled={busy === meta.id}
                      onClick={() => void run(meta.id, () => cancelConnect(meta.id as AccountPlatform))}
                    >
                      Cancel
                    </Button>
                  ) : (
                    <Button
                      disabled={busy === meta.id}
                      onClick={() =>
                        void run(meta.id, () => startConnect(meta.id as AccountPlatform))
                      }
                    >
                      Connect
                    </Button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}

      <p className="m-0 text-[13px] text-[#5A625C]">
        Connecting opens the platform&apos;s own consent screen. OAuth client credentials are not
        configured in this build, so Connect stops at a 501 until an operator adds them.
      </p>
    </div>
  );
}
