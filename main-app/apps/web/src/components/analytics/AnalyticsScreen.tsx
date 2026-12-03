"use client";

import { useEffect, useState } from "react";
import { getHistory, type AnalyticsHistory } from "@/lib/api/analyticsHistory";

const SERIES = [
  { key: "published" as const, label: "Published", color: "#12A150" },
  { key: "scheduled" as const, label: "Scheduled", color: "#0F2A1B" },
];

/**
 * Analytics: the last 14 days straight from the tenant's rows. When the window
 * has no posts at all we say so instead of drawing a flat line that looks like
 * a data bug.
 */
export function AnalyticsScreen() {
  const [data, setData] = useState<AnalyticsHistory | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    let live = true;
    getHistory()
      .then((res) => {
        if (!live) return;
        if (res.ok) setData(res.data);
        else setError(res.error === "network" ? "Could not reach the server." : "Could not load analytics.");
      })
      .finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, []);

  const days = data?.days ?? [];
  const peak = Math.max(1, ...days.map((d) => Math.max(d.published, d.scheduled)));
  const empty = (data?.totals.published ?? 0) + (data?.totals.scheduled ?? 0) === 0;

  return (
    <div className="mx-auto w-full max-w-5xl px-6 py-10">
      <header className="mb-8">
        <h1 className="text-3xl font-semibold">Analytics</h1>
        <p className="mt-2 text-sm text-neutral-600">
          Last {data?.windowDays ?? 14} days. Counted from this workspace&apos;s posts.
        </p>
      </header>

      {loading && <p className="text-sm text-neutral-500">Loading…</p>}
      {error && (
        <p className="text-sm text-red-600" role="alert">
          {error}
        </p>
      )}

      {data && (
        <>
          <dl className="mb-10 grid grid-cols-2 gap-4 sm:grid-cols-3">
            {SERIES.map((s) => (
              <div key={s.key} className="rounded-xl border border-neutral-200 p-4">
                <dt className="text-xs uppercase tracking-wide text-neutral-500">{s.label}</dt>
                <dd className="mt-1 text-2xl font-semibold" data-testid={`total-${s.key}`}>
                  {data.totals[s.key]}
                </dd>
              </div>
            ))}
            <div className="rounded-xl border border-neutral-200 p-4">
              <dt className="text-xs uppercase tracking-wide text-neutral-500">Engagement</dt>
              <dd className="mt-1 text-2xl font-semibold" data-testid="total-engagement">
                {data.totals.engagement}
              </dd>
            </div>
          </dl>

          <section aria-label="Daily posts" data-testid="history-chart">
            <div className="flex h-48 items-end gap-1">
              {days.map((d) => (
                <div key={d.date} className="flex flex-1 flex-col items-center gap-1">
                  <div className="flex h-40 w-full items-end justify-center gap-0.5">
                    {SERIES.map((s) => (
                      <div
                        key={s.key}
                        title={`${d.date} · ${s.label}: ${d[s.key]}`}
                        style={{
                          height: `${(d[s.key] / peak) * 100}%`,
                          background: s.color,
                          minHeight: d[s.key] > 0 ? 2 : 0,
                        }}
                        className="w-1/2 rounded-t"
                        data-value={d[s.key]}
                      />
                    ))}
                  </div>
                  <span className="text-[10px] text-neutral-500">{d.label}</span>
                </div>
              ))}
            </div>
            <div className="mt-4 flex gap-4 text-xs text-neutral-600">
              {SERIES.map((s) => (
                <span key={s.key} className="inline-flex items-center gap-1">
                  <span className="inline-block h-2 w-2 rounded-sm" style={{ background: s.color }} />
                  {s.label}
                </span>
              ))}
            </div>
          </section>

          {empty && (
            <p className="mt-6 text-sm text-neutral-600" data-testid="history-empty">
              No posts in this window yet, so the chart has nothing to plot. Publish or schedule a
              post and it shows up here the same day.
            </p>
          )}
        </>
      )}
    </div>
  );
}
